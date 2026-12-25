import { describe, expect, it } from 'vitest';

import { applyFleetCounts, homeFrom, rowFrom, type HomeWire } from './home';
import { applyPatchFor } from './patch';

function wire(fleet: HomeWire['fleet']): HomeWire {
  return {
    projects: [],
    agents: [],
    fleet,
    unseen: [],
    accounts: {
      loading: [],
      all_loaded: true,
      gateway: { ready: true, port: 8787, bind_error: null },
      usage: [],
    },
    connectors: {},
    dictate: {} as HomeWire['dictate'],
    voice: {} as HomeWire['voice'],
    forge_version: 'test',
    forge_version_short: 'test',
    boot_id: 'boot',
    service_status: null,
    biometric: { outcome: 'read', value: [] },
    vault: null,
  };
}

/** One fleet row, the figures a task set can move. */
function row(project: string): HomeWire['fleet'][number] {
  return {
    project,
    live_threads: 2,
    slots: 4,
    queue: 9,
    waiting_on_user: 9,
    attention: [],
    rows: 9,
    misses: [],
  };
}

describe('the fleet row a task frame carries', () => {
  it('counts the ready queue, the waits on the person and the rows', () => {
    const before = wire([row('proj'), row('other')]);
    const after = applyFleetCounts(before, 'proj', [
      { id: 't1', status: 'pending', owner: null, waiting_on: null, reserved: null },
      { id: 't2', status: 'pending', owner: { org: 'o', project: 'proj', label: 'orchestrator' } },
      {
        id: 't3',
        status: 'waiting',
        owner: null,
        waiting_on: {
          kind: 'user',
          detail: null,
          on: [],
          verification: false,
          parked: false,
        },
      },
      { id: 't4', status: 'in_progress', owner: null, waiting_on: null },
      { id: 't5', status: 'pending', owner: null, waiting_on: null, reserved: 'user' },
    ]);

    const held = after?.fleet.find((entry) => entry.project === 'proj');
    expect(held?.queue, 'only the unowned, unreserved, unwaiting pending row is ready').toBe(1);
    expect(held?.waiting_on_user, 'the decision wait is on the person').toBe(1);
    expect(held?.rows, 'the row count is the set').toBe(5);
    // The server's own derivation is not the frame's to move.
    expect(held?.live_threads, 'a task frame moved the thread count').toBe(2);
    expect(after?.fleet[1], 'another project was touched').toEqual(row('other'));
  });

  it('applies nothing without a snapshot, or to a project it does not hold', () => {
    expect(applyFleetCounts(null, 'proj', []), 'a frame landed before the first read').toBeNull();
    const before = wire([row('proj')]);
    // **A project the draw does not hold has nowhere to apply into**, so the
    // caller's owed read still runs (#3074 review).
    expect(
      applyFleetCounts(before, 'elsewhere', [{ id: 't', status: 'pending' }]),
      'a frame for an unknown project read as applied',
    ).toBeNull();
  });

  it('counts a verification wait on the person only when the row carries its own gate', () => {
    const before = wire([row('proj')]);
    const after = applyFleetCounts(before, 'proj', [
      {
        id: 't1',
        status: 'waiting',
        waiting_on: { kind: 'user', verification: true, detail: null, on: [] },
        verify: 'user',
      },
      {
        id: 't2',
        status: 'waiting',
        waiting_on: { kind: 'user', verification: true, detail: null, on: [] },
        verify: null,
      },
    ]);
    expect(
      after?.fleet[0]?.waiting_on_user,
      'the inherited-gate park was counted as an ask on the person',
    ).toBe(1);
  });

  /** **A null section is a server saying none**, not a record this build
   *  cannot read: voice draws off and dictation draws its empty snapshot,
   *  exactly as an absent section does. */
  it('reads a null voice or dictate section as absent', () => {
    const read = homeFrom({
      ...wire([]),
      voice: null,
      dictate: null,
    } as unknown as HomeWire);
    expect(read.voice).toEqual({ enabled: false });
    expect(read.dictate).toEqual({
      enabled: false,
      snapshot: { models: [], failure: null },
    });
  });

  /** **A section that states no optional field draws the neutral value**,
   *  never an `undefined` a renderer would print. */
  it('defaults the optional fields a section leaves out', () => {
    const read = homeFrom({
      ...wire([]),
      voice: { enabled: true },
      dictate: {},
    } as unknown as HomeWire);
    expect(read.dictate.snapshot.failure).toBeNull();
  });

  /** **A chip state this build cannot name draws as the neutral one.** A
   *  project row carrying a state a newer server invented must read as a
   *  chip, not as a value a renderer would compare against nothing. */
  it('reads a chip state this build cannot name as the neutral one', () => {
    const project = {
      project: {
        key: 'k',
        name: 'proj',
        org: 'TestOrg',
        accounts: [],
        fallback_accounts: [],
        has_model: false,
        last_activity: null,
      },
      work: { branch: null, changed: null, gate: 'in_repo' },
      would_bind: false,
      chip: { account_name: 'Acct', state: 'a-state-this-build-cannot-name' },
    };
    const read = homeFrom({ ...wire([]), projects: [project] } as unknown as HomeWire);
    expect(read.projects[0]?.chip?.state).toBe('normal');
  });
});

describe('the vault fields on the home read', () => {
  const enrolment = {
    id: 'device-1',
    device: 'Chrome on macOS (3f2a9c1b)',
    created_at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
    purposes: [
      {
        purpose: 'vault',
        created_at: { secs_since_epoch: 1, nanos_since_epoch: 0 },
        last_used_at: null,
      },
    ],
  };

  /** **A null enrolment list is no device enrolled**, not a failed read. */
  it('reads a null enrolment list as no device enrolled', () => {
    const read = homeFrom({ ...wire([]), biometric: null } as unknown as HomeWire);
    expect(read.biometric).toEqual({ outcome: 'read', value: [] });
  });

  it('narrows a readable enrolment list and the vault state', () => {
    const read = homeFrom({
      ...wire([]),
      biometric: { outcome: 'read', value: [enrolment] },
      vault: { locked: true, idle_minutes: 5 },
    } as unknown as HomeWire);

    expect(read.biometric).toEqual({ outcome: 'read', value: [enrolment] });
    expect(read.vault).toEqual({ locked: true, idle_minutes: 5 });
  });

  it('narrows an absent vault as no vault, and a missing idle bound as null', () => {
    expect(homeFrom({ ...wire([]), vault: undefined } as unknown as HomeWire).vault).toBeNull();
    expect(
      homeFrom({ ...wire([]), vault: { locked: false } } as unknown as HomeWire).vault,
    ).toEqual({ locked: false, idle_minutes: null });
  });

  /** **A malformed list is the failed half, not an empty one.** "No device is
   *  enrolled" and "the list could not be read" are different sentences the
   *  home card and vault page draw. */
  it('reads a malformed enrolment list as a failed read', () => {
    const notAList = homeFrom({
      ...wire([]),
      biometric: { outcome: 'read', value: 'not-a-list' },
    } as unknown as HomeWire);
    expect(notAList.biometric.outcome).toBe('failed');

    const brokenEntry = homeFrom({
      ...wire([]),
      biometric: { outcome: 'read', value: [{ id: 7, device: 'name', purposes: [] }] },
    } as unknown as HomeWire);
    expect(brokenEntry.biometric).toEqual({
      outcome: 'failed',
      value: 'the enrolment list held an entry this build cannot read',
    });

    const unreadable = homeFrom({
      ...wire([]),
      biometric: { outcome: 'something-new', value: [] },
    } as unknown as HomeWire);
    expect(unreadable.biometric.outcome).toBe('failed');
  });

  /** **A purpose's stamps are read by the vault page**, so an entry whose
   *  purpose record this build cannot read fails here instead of throwing
   *  there. */
  it('fails an enrolment whose purpose record or stamp is unreadable', () => {
    const failed = {
      outcome: 'failed',
      value: 'the enrolment list held an entry this build cannot read',
    };
    const malformedPurpose = homeFrom({
      ...wire([]),
      biometric: {
        outcome: 'read',
        value: [
          {
            ...enrolment,
            purposes: [{ purpose: 7, created_at: enrolment.created_at, last_used_at: null }],
          },
        ],
      },
    } as unknown as HomeWire);
    expect(malformedPurpose.biometric).toEqual(failed);

    const badPurposeStamp = homeFrom({
      ...wire([]),
      biometric: {
        outcome: 'read',
        value: [
          {
            ...enrolment,
            purposes: [{ purpose: 'vault', created_at: 'yesterday', last_used_at: null }],
          },
        ],
      },
    } as unknown as HomeWire);
    expect(badPurposeStamp.biometric).toEqual(failed);

    const badLastUsed = homeFrom({
      ...wire([]),
      biometric: {
        outcome: 'read',
        value: [
          {
            ...enrolment,
            purposes: [{ purpose: 'vault', created_at: enrolment.created_at, last_used_at: 5 }],
          },
        ],
      },
    } as unknown as HomeWire);
    expect(badLastUsed.biometric).toEqual(failed);

    const missingCreated = homeFrom({
      ...wire([]),
      biometric: { outcome: 'read', value: [{ ...enrolment, created_at: undefined }] },
    } as unknown as HomeWire);
    expect(missingCreated.biometric).toEqual(failed);

    const nonObjectCreated = homeFrom({
      ...wire([]),
      biometric: { outcome: 'read', value: [{ ...enrolment, created_at: 12 }] },
    } as unknown as HomeWire);
    expect(nonObjectCreated.biometric).toEqual(failed);

    const nonObjectPurpose = homeFrom({
      ...wire([]),
      biometric: { outcome: 'read', value: [{ ...enrolment, purposes: ['vault'] }] },
    } as unknown as HomeWire);
    expect(nonObjectPurpose.biometric).toEqual(failed);
  });

  it("passes the server's own failure reason through", () => {
    const read = homeFrom({
      ...wire([]),
      biometric: { outcome: 'failed', value: 'the store could not be read' },
    } as unknown as HomeWire);
    expect(read.biometric).toEqual({ outcome: 'failed', value: 'the store could not be read' });
  });

  /** **Both fields cross a home patch whole.** A lock or enrolment change is
   *  applied by the patch, then narrowed by the same read that narrows the
   *  snapshot. */
  it('carries both fields whole through a home patch', () => {
    const patched = applyPatchFor('home', wire([]), {
      vault: { locked: false, idle_minutes: 10 },
      biometric: { outcome: 'read', value: [enrolment] },
    }) as HomeWire;

    expect(patched.vault).toEqual({ locked: false, idle_minutes: 10 });
    expect(patched.biometric).toEqual({ outcome: 'read', value: [enrolment] });

    const read = homeFrom(patched);
    expect(read.vault).toEqual({ locked: false, idle_minutes: 10 });
    expect(read.biometric).toEqual({ outcome: 'read', value: [enrolment] });
  });
});

describe('a board row with a dependency set and a blocks list', () => {
  const row = (over: Record<string, unknown>) =>
    rowFrom({
      task: {
        id: 't-1',
        project_name: 'proj',
        subject: 'a blocking row',
        status: 'waiting',
        links: [],
        created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      },
      worked_secs: 0,
      updated_secs_ago: 0,
      owner_live: true,
      marks: { ready: false, in_review: false, overdue: false, stale: false, to_close: false },
      rollup: null,
      parent_subject: null,
      history: [],
      history_total: 0,
      ...over,
    });

  it('narrows a waiting on array and reads absent blocks as empty', () => {
    const listed = row({
      task: {
        id: 't-1',
        project_name: 'proj',
        subject: 'a blocking row',
        status: 'waiting',
        links: [],
        created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        waiting_on: {
          kind: 'dependency',
          detail: null,
          on: ['t-9', 7, 't-10'],
          verification: false,
        },
      },
      blocks: ['w-1', null, 'w-2'],
    });
    expect(listed.task.waiting_on?.on, 'the string ids of the array survive').toEqual([
      't-9',
      't-10',
    ]);
    expect(listed.blocks, 'the string ids of blocks survive').toEqual(['w-1', 'w-2']);

    const legacy = row({
      task: {
        id: 't-1',
        project_name: 'proj',
        subject: 'a legacy row',
        status: 'waiting',
        links: [],
        created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        waiting_on: { kind: 'dependency', detail: null, on: 't-9', verification: false },
      },
    });
    expect(legacy.task.waiting_on?.on, 'a legacy single id keeps its one blocker').toEqual(['t-9']);
    expect(legacy.blocks, 'absent blocks read as empty').toEqual([]);

    const malformed = row({
      task: {
        id: 't-1',
        project_name: 'proj',
        subject: 'a malformed row',
        status: 'waiting',
        links: [],
        created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        waiting_on: { kind: 'dependency', detail: null, on: 5, verification: false },
      },
      blocks: 'not-a-list',
    });
    expect(malformed.task.waiting_on?.on).toEqual([]);
    expect(malformed.blocks).toEqual([]);
  });

  it('dedupes repeated ids in a wait set and a blocks list, preserving the first order', () => {
    const repeated = row({
      task: {
        id: 't-1',
        project_name: 'proj',
        subject: 'a repeated row',
        status: 'waiting',
        links: [],
        created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
        waiting_on: {
          kind: 'dependency',
          detail: null,
          on: ['t-9', 't-9', 't-10', 't-9'],
          verification: false,
        },
      },
      blocks: ['w-1', 'w-2', 'w-1', 'w-2'],
    });
    expect(repeated.task.waiting_on?.on).toEqual(['t-9', 't-10']);
    expect(repeated.blocks).toEqual(['w-1', 'w-2']);
  });
});
