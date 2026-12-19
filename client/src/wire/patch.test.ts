import { describe, expect, it } from 'vitest';

import type { Subject } from '../protocol';
import { boardFrom, type BoardWire } from './board';
import type { HomeWire } from './home';
import { applyPatchFor } from './patch';

const HOME: Subject = 'home';
const BOARD: Subject = { board: { org: 'TestOrg', name: 'proj' } };
const SEAT: Subject = { session: { org: 'TestOrg', project: 'proj', label: 'orchestrator' } };

function aHome(): HomeWire {
  return {
    projects: [
      {
        project: { org: 'TestOrg', name: 'proj' },
        work: { branch: 'main', changed: 0, gate: 'in_repo' },
        would_bind: true,
        chip: null,
      },
    ],
    agents: [
      {
        slot: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
        label: 'orchestrator',
        lifecycle: 'Idle',
      },
    ],
    fleet: [{ project: 'proj', live_threads: 1 }],
    unseen: [],
    accounts: { loading: [] },
    connectors: { gotify: { connected: false }, slack: { connected_workspaces: [] } },
    dictate: { enabled: false, snapshot: null },
    voice: { enabled: false },
    cli_version: null,
    forge_version: '1',
    forge_version_short: 'abc',
    boot_id: 'b',
    service_status: null,
  } as unknown as HomeWire;
}

function aBoard(): BoardWire {
  return {
    projects: [
      {
        project: { org: 'TestOrg', name: 'proj' },
        rows: [{ task: { id: 't1', project_name: 'proj', status: 'pending' } }],
        rows_total: 1,
        crons: [],
        connectors: { gotify: [], slack: [] },
      },
    ],
  } as unknown as BoardWire;
}

describe('applying a patch', () => {
  /**
   * **A home project is addressed by org and name**, so its activity moving
   * inside its view patches that project rather than reading as one removed
   * and another added.
   */
  it('keys a home project by its org and name, not the whole view', () => {
    const home = aHome();
    const full = {
      ...home,
      projects: [
        {
          ...home.projects[0],
          project: {
            ...(home.projects[0]?.project as object),
            path: '/p',
            last_activity: null,
          },
        },
      ],
    } as unknown as HomeWire;
    const at = { secs_since_epoch: 1_700_000_000, nanos_since_epoch: 0 };
    const patched = applyPatchFor(HOME, full, {
      projects: [
        {
          op: 'set',
          id: { org: 'TestOrg', name: 'proj' },
          record: {
            project: { ...(full.projects[0]?.project as object), last_activity: at },
          },
        },
      ],
    }) as HomeWire;
    expect(patched.projects).toHaveLength(1);
    expect(patched.projects[0]?.project).toEqual({
      ...(full.projects[0]?.project as object),
      last_activity: at,
    });
    expect(patched.projects[0]?.work).toEqual(full.projects[0]?.work);
    expect(patched.projects[0]?.would_bind).toBe(full.projects[0]?.would_bind);
  });

  /**
   * **A home project's patch carries only the fields that moved**, written
   * over the entry it patches; a cleared optional crosses as a present null.
   */
  it('merges a home project partial record over the entry it patches', () => {
    const home = aHome();
    const chipped = applyPatchFor(HOME, home, {
      projects: [
        {
          op: 'set',
          id: { org: 'TestOrg', name: 'proj' },
          record: { chip: { account_name: 'Acct', state: 'rate_limited' }, would_bind: false },
        },
      ],
    }) as HomeWire;
    expect(chipped.projects).toHaveLength(1);
    expect(chipped.projects[0], 'the merge reused the base entry').not.toBe(home.projects[0]);
    expect(home.projects[0]?.chip, 'the base entry was mutated').toBeNull();
    expect(home.projects[0]?.would_bind, 'the base entry was mutated').toBe(true);
    expect(chipped.projects[0]?.project).toEqual(home.projects[0]?.project);
    expect(chipped.projects[0]?.work).toEqual(home.projects[0]?.work);
    expect(chipped.projects[0]?.would_bind).toBe(false);
    expect(chipped.projects[0]?.chip).toEqual({ account_name: 'Acct', state: 'rate_limited' });

    const cleared = applyPatchFor(HOME, chipped, {
      projects: [{ op: 'set', id: { org: 'TestOrg', name: 'proj' }, record: { chip: null } }],
    }) as HomeWire;
    expect(cleared.projects[0], 'the clear reused the chipped entry').not.toBe(chipped.projects[0]);
    expect(chipped.projects[0]?.chip, 'the chipped entry was mutated').toEqual({
      account_name: 'Acct',
      state: 'rate_limited',
    });
    expect(cleared.projects[0]?.chip).toBeNull();
    expect(cleared.projects[0]?.project).toEqual(home.projects[0]?.project);
    expect(cleared.projects[0]?.would_bind).toBe(false);

    const fresh = {
      project: { org: 'TestOrg', name: 'other', last_activity: null },
      work: { branch: 'main', changed: 0, gate: 'in_repo' },
      would_bind: true,
      chip: null,
    };
    const added = applyPatchFor(HOME, home, {
      projects: [{ op: 'set', id: { org: 'TestOrg', name: 'other' }, record: fresh }],
    }) as HomeWire;
    expect(added.projects).toHaveLength(2);
    expect(added.projects[0]).toEqual(home.projects[0]);
    expect(added.projects[1]).toEqual(fresh);
  });

  /** **The home's lists replace by id and removals take an id out.** */
  it('sets, replaces and removes home entries', () => {
    const home = aHome();
    const renamed = applyPatchFor(HOME, home, {
      agents: [
        {
          op: 'set',
          id: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
          record: {
            slot: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
            label: 'renamed',
            lifecycle: 'Running',
          },
        },
      ],
    }) as HomeWire;
    expect(renamed.agents[0]?.label).toBe('renamed');
    expect(renamed.agents).toHaveLength(1);

    const added = applyPatchFor(HOME, home, {
      agents: [
        {
          op: 'set',
          id: { org: 'TestOrg', project: 'proj', label: 'w1' },
          record: {
            slot: { org: 'TestOrg', project: 'proj', label: 'w1' },
            label: 'w1',
            lifecycle: 'Idle',
          },
        },
      ],
    }) as HomeWire;
    expect(added.agents.map((agent) => agent.label)).toEqual(['orchestrator', 'w1']);

    const removed = applyPatchFor(HOME, home, {
      projects: [{ op: 'removed', id: { org: 'TestOrg', name: 'proj' } }],
    }) as HomeWire;
    expect(removed.projects).toEqual([]);
  });

  /** Every other field is replaced whole, and a cleared optional crosses as
   * the record's own `null`. */
  it('replaces whole fields and clears an optional one', () => {
    const home = aHome();
    const patched = applyPatchFor(HOME, home, {
      cli_version: { installed: '2', latest: '2' },
      service_status: null,
    }) as HomeWire;
    expect(patched.cli_version).toEqual({ installed: '2', latest: '2' });
    expect(patched.service_status).toBeNull();

    const cleared = applyPatchFor(
      HOME,
      { ...home, cli_version: { installed: '1', latest: '1' } },
      { cli_version: null },
    ) as HomeWire;
    expect(cleared.cli_version).toBeNull();
  });

  /** **The board's rows travel by task id inside their project's entry**, and
   * a project the client never read arrives with its whole board. */
  it('sets and removes board rows inside a project entry', () => {
    const board = aBoard();
    const patched = applyPatchFor(BOARD, board, {
      projects: [
        {
          op: 'set',
          identity: { org: 'TestOrg', name: 'proj' },
          board: {
            rows: [
              {
                op: 'set',
                id: 't1',
                record: { task: { id: 't1', project_name: 'proj', status: 'completed' } },
              },
              {
                op: 'set',
                id: 't2',
                record: { task: { id: 't2', project_name: 'proj', status: 'pending' } },
              },
            ],
          },
        },
      ],
    }) as BoardWire;
    const rows = patched.projects[0]?.rows ?? [];
    expect(rows.map((row) => row.task.id)).toEqual(['t1', 't2']);
    expect(rows[0]?.task.status).toBe('completed');

    const removed = applyPatchFor(BOARD, board, {
      projects: [
        {
          op: 'set',
          identity: { org: 'TestOrg', name: 'proj' },
          board: { rows: [{ op: 'removed', id: 't1' }] },
        },
      ],
    }) as BoardWire;
    expect(removed.projects[0]?.rows).toEqual([]);

    const fresh = applyPatchFor(
      BOARD,
      { projects: [] },
      {
        projects: [
          {
            op: 'set',
            identity: { org: 'TestOrg', name: 'proj' },
            board: { rows: [], crons: [], connectors: { gotify: [], slack: [] } },
          },
        ],
      },
    ) as BoardWire;
    expect(fresh.projects[0]?.project).toEqual({ org: 'TestOrg', name: 'proj' });
  });

  /**
   * **A row's derived blocks list crosses the patch and the board narrowing.**
   * The board patch carries the set row record with its `blocks` array, and
   * `boardFrom` narrows it onto the drawn row the page reads.
   */
  it('carries a board row blocks list through the patch and the board narrowing', () => {
    const patched = applyPatchFor(BOARD, aBoard(), {
      projects: [
        {
          op: 'set',
          identity: { org: 'TestOrg', name: 'proj' },
          board: {
            rows: [
              {
                op: 'set',
                id: 't1',
                record: {
                  task: { id: 't1', project_name: 'proj', status: 'in_progress' },
                  blocks: ['w1', 'w2'],
                },
              },
            ],
          },
        },
      ],
    });
    const parsed = boardFrom(patched as BoardWire);
    if (parsed === null) throw new Error('the patched board did not narrow');
    expect(parsed.projects[0]?.rows[0]?.task.id).toBe('t1');
    expect(parsed.projects[0]?.rows[0]?.blocks).toEqual(['w1', 'w2']);
  });

  /** **A seat's patch is whole fields**, the same form the small records
   * use - no entries, no ids. */
  it('replaces a seat field whole', () => {
    const record = {
      slot: SEAT.session,
      composer: { machine: null, bind: 'hold', mode: 'toggle', notice: null },
      reviews: { threads: { outcome: 'unknown', value: 'absent' } },
    };
    const patched = applyPatchFor(SEAT, record, {
      composer: { machine: 'compacting', bind: 'hold', mode: 'toggle', notice: null },
    }) as typeof record;
    expect(patched.composer.machine).toBe('compacting');
    expect(patched.reviews).toEqual(record.reviews);

    const small = applyPatchFor(
      'extensions',
      { snapshot: null, update_run: null, lsp: [] },
      {
        lsp: [{ server: 'rust-analyzer', on_path: true }],
      },
    ) as { lsp: unknown[] };
    expect(small.lsp).toHaveLength(1);
  });

  /** **A patch this client cannot read comes back `null`**, so the socket can
   * hold it and ask for one whole read rather than dropping it (rule 25). */
  it('refuses a shape it cannot read', () => {
    expect(applyPatchFor(HOME, null, { cli_version: null })).toBeNull();
    expect(applyPatchFor(BOARD, aBoard(), { projects: 'not a list' })).toBeNull();
    expect(applyPatchFor(HOME, aHome(), { agents: [{ op: 'set' }] })).toBeNull();
    expect(applyPatchFor(HOME, aHome(), { projects: [{ op: 'weird' }] })).toBeNull();
    expect(
      applyPatchFor(HOME, aHome(), {
        projects: [
          {
            op: 'set',
            id: { org: 'TestOrg', name: 'proj' },
            record: 'not a bag',
          },
        ],
      }),
    ).toBeNull();
    expect(applyPatchFor('dictate', null, {})).toBeNull();
  });
});
