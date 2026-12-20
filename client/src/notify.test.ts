// @vitest-environment jsdom
import { get } from 'svelte/store';
import { afterEach, describe, expect, it, vi } from 'vitest';

import { homeWire } from './dev/fixture.data';
import { askState, rising, waitsRising, waitRows, type AskState } from './notify';
import { askWords, waitWords } from './notify/format';
import type { AgentRow, HomeWire, PendingKind } from './wire/home';
import type { SessionSlot } from './wire/types';

const ORCHESTRATOR: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };
const OTHER: SessionSlot = { org: 'Busytools', project: 'forge', label: 'thread' };

function row(slot: SessionSlot, over: Partial<AgentRow> = {}): AgentRow {
  return {
    slot,
    label: slot.label,
    lifecycle: 'Running',
    heal_attempt: null,
    heal_attempts: null,
    has_background_work: false,
    pending: null,
    pending_depth: 0,
    pending_seq: 0,
    last_activity: null,
    reason: null,
    failed_turn: null,
    died: false,
    engine: null,
    tree: null,
    work: null,
    ...over,
  };
}

/** State after the launch read: seeded, with nothing announced. */
function launched(): AskState {
  const state = askState();
  rising(state, 'run-1', [], null, true);
  return state;
}

afterEach(() => {
  vi.unstubAllGlobals();
  vi.restoreAllMocks();
});

describe('which asks are news', () => {
  /// **A first read is the launch's own history.** A reload with three parked
  /// asks announces none of them.
  it('seeds the first read without announcing it', () => {
    const marks = askState();
    const parked = [
      row(ORCHESTRATOR, { pending: 'question', pending_depth: 1, pending_seq: 1 }),
      row(OTHER, { pending: 'permission', pending_depth: 1, pending_seq: 1 }),
    ];
    expect(rising(marks, 'run-1', parked, null, true), 'launch is not news').toEqual([]);
    expect(rising(marks, 'run-1', parked, null, true), 'and the second read agrees').toEqual([]);
  });

  /// **An ask on another seat is news.**
  it('announces an ask on a seat the person is not looking at', () => {
    const notices = rising(
      launched(),
      'run-1',
      [row(OTHER, { pending: 'question', pending_depth: 1, pending_seq: 1 })],
      ORCHESTRATOR,
      true,
    );
    expect(notices).toEqual([{ slot: OTHER, kind: 'question' }]);
  });

  /// **The seat on screen is the person's own answer while they look at it**,
  /// and the same ask is announced once they look away.
  it('holds the seat on screen until it is no longer looked at', () => {
    const marks = launched();
    const rows = [row(ORCHESTRATOR, { pending: 'permission', pending_depth: 1, pending_seq: 1 })];
    expect(rising(marks, 'run-1', rows, ORCHESTRATOR, true), 'looked at, not announced').toEqual(
      [],
    );
    expect(
      rising(marks, 'run-1', rows, ORCHESTRATOR, false),
      'the window lost focus, so it is news',
    ).toEqual([{ slot: ORCHESTRATOR, kind: 'permission' }]);
  });

  /// **A second ask of the same kind on one seat is news**, because the
  /// server numbers each arrival: a second Slack draft is seq 2, never the
  /// first draft's identity. The first read carries the first draft, so a
  /// rule that ignored the number would call the second read the same ask.
  it('announces a second draft on the same seat when its number moves', () => {
    const marks = askState();
    const first = [row(OTHER, { pending: 'slack_draft', pending_depth: 1, pending_seq: 1 })];
    expect(rising(marks, 'run-1', first, null, true), 'the launch seeds it').toEqual([]);
    const second = [row(OTHER, { pending: 'slack_draft', pending_depth: 2, pending_seq: 2 })];
    expect(rising(marks, 'run-1', second, null, true)).toEqual([
      { slot: OTHER, kind: 'slack_draft' },
    ]);
    expect(rising(marks, 'run-1', second, null, true), 'the same read is not news').toEqual([]);
  });

  /// **A re-read is not a new ask.** The identity is the ask's sequence.
  it('does not announce the same ask twice', () => {
    const marks = launched();
    const rows = [row(OTHER, { pending: 'question', pending_depth: 1, pending_seq: 4 })];
    expect(rising(marks, 'run-1', rows, ORCHESTRATOR, true)).toHaveLength(1);
    expect(
      rising(marks, 'run-1', rows, ORCHESTRATOR, true),
      'the second read is the same ask',
    ).toEqual([]);
  });

  /// **Answering one of three is not an ask.** The sequence stays where it
  /// was, so a depth that shrinks is the batch, not news.
  it('does not announce a batch an answer shrank', () => {
    const marks = launched();
    const three = [row(OTHER, { pending: 'permission', pending_depth: 3, pending_seq: 5 })];
    expect(rising(marks, 'run-1', three, ORCHESTRATOR, true)).toHaveLength(1);
    expect(
      rising(
        marks,
        'run-1',
        [row(OTHER, { pending: 'permission', pending_depth: 2, pending_seq: 5 })],
        ORCHESTRATOR,
        true,
      ),
      'one answered, none arrived',
    ).toEqual([]);
  });

  /// **An ask replacing another at the same depth is news**, which a
  /// kind-and-depth identity could not see.
  it('announces an ask replaced at the same depth', () => {
    const marks = launched();
    expect(
      rising(
        marks,
        'run-1',
        [row(OTHER, { pending: 'question', pending_depth: 1, pending_seq: 5 })],
        ORCHESTRATOR,
        true,
      ),
    ).toHaveLength(1);
    expect(
      rising(
        marks,
        'run-1',
        [row(OTHER, { pending: 'permission', pending_depth: 1, pending_seq: 6 })],
        ORCHESTRATOR,
        true,
      ),
      'a different ask took its place',
    ).toEqual([{ slot: OTHER, kind: 'permission' }]);
  });

  /// **A forge restart starts the counter again, so the run scopes the mark**:
  /// a mark from the dead run cannot swallow this run's first ask.
  it('scopes a mark to the server run', () => {
    const marks = launched();
    expect(
      rising(
        marks,
        'run-1',
        [row(OTHER, { pending: 'question', pending_depth: 1, pending_seq: 1 })],
        ORCHESTRATOR,
        true,
      ),
    ).toHaveLength(1);
    expect(
      rising(
        marks,
        'run-1',
        [row(OTHER, { pending: 'question', pending_depth: 1, pending_seq: 1 })],
        ORCHESTRATOR,
        true,
      ),
      'the same run and number is the same ask',
    ).toEqual([]);
    expect(
      rising(
        marks,
        'run-2',
        [row(OTHER, { pending: 'question', pending_depth: 1, pending_seq: 1 })],
        ORCHESTRATOR,
        true,
      ),
      'the next run numbered 1 again is a different ask',
    ).toHaveLength(1);
  });

  /// **Answered asks clear the mark.** Otherwise the next ask on the same seat
  /// would be swallowed by the one before it.
  it('announces again after the ask is answered and a new one arrives', () => {
    const marks = launched();
    expect(
      rising(
        marks,
        'run-1',
        [row(OTHER, { pending: 'question', pending_depth: 1, pending_seq: 1 })],
        ORCHESTRATOR,
        true,
      ),
    ).toHaveLength(1);
    expect(rising(marks, 'run-1', [row(OTHER)], ORCHESTRATOR, true)).toEqual([]);
    expect(
      rising(
        marks,
        'run-1',
        [row(OTHER, { pending: 'question', pending_depth: 1, pending_seq: 2 })],
        ORCHESTRATOR,
        true,
      ),
      'a new question is news',
    ).toHaveLength(1);
  });
});

describe('which decision waits are news', () => {
  const at = (secs: number) => ({ secs_since_epoch: secs, nanos_since_epoch: 0 });

  /// **A fleet row's waits are named with the seat that raised them**, and
  /// the seat carries its project's org - the fleet row names only the
  /// project, and a route built from an empty org opens nothing.
  it('reads the waits off the home wire with their seat and org', () => {
    const wire: HomeWire = {
      ...homeWire,
      fleet: [
        {
          project: 'proj',
          live_threads: 1,
          slots: 2,
          queue: 0,
          waiting_on_user: 2,
          attention: [
            {
              task: 't1',
              owner: 'w1',
              subject: 'the parser',
              words: 'sign this off',
              at: at(5),
            },
            {
              task: 't2',
              owner: 'w1',
              subject: 'the vault',
              words: 'look at this',
              at: at(6),
              raised_at: at(7),
            },
          ],
          rows: 1,
          misses: [],
        },
      ],
    };
    expect(waitRows(wire)).toEqual([
      {
        slot: { org: 'TestOrg', project: 'proj', label: 'w1' },
        task: 't1',
        words: 'sign this off',
        at: at(5),
        raised_at: null,
      },
      {
        slot: { org: 'TestOrg', project: 'proj', label: 'w1' },
        task: 't2',
        words: 'look at this',
        at: at(6),
        raised_at: at(7),
      },
    ]);
  });

  /// **A wait is announced once, and a launch announces none.** Its identity
  /// is the task and the moment the wait began - task data, so a server
  /// restart leaves the same open waits the same, and a re-read is not news.
  it('announces a decision wait once, and nothing at boot', () => {
    const state = askState();
    const first = waitsRising(state, [
      { slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5) },
    ]);
    expect(first, 'the launch seeds').toEqual([]);
    const again = waitsRising(state, [
      { slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5) },
    ]);
    expect(again, 'the same wait is not news').toEqual([]);
    const second = waitsRising(state, [
      { slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5) },
      { slot: ORCHESTRATOR, task: 't2', words: 'look at this', at: at(9) },
    ]);
    expect(second, 'the raise is one notice naming the one new ask').toEqual([
      { slot: ORCHESTRATOR, task: 't2', words: 'look at this', more: 0 },
    ]);
    expect(second.map(waitWords), 'the notification names the seat and the ask').toEqual([
      { title: 'forge \u{b7} forge', body: 'look at this' },
    ]);
  });

  /// **The task is half the mark**: two waits entering waiting at the same
  /// moment on one seat are two raises, and the second is news.
  it('announces a second task that began at the same moment', () => {
    const state = askState();
    waitsRising(state, [{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5) }]);
    expect(
      waitsRising(state, [
        { slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5) },
        { slot: ORCHESTRATOR, task: 't2', words: 'look at this', at: at(5) },
      ]),
      'the task, not only the moment, makes a wait distinct',
    ).toEqual([{ slot: ORCHESTRATOR, task: 't2', words: 'look at this', more: 0 }]);
  });

  /// **The wait's moment is its identity**: the same task raised again with a
  /// later start is news, and a restart (which changes no task data) is not.
  it('announces a wait raised again at a new moment', () => {
    const state = askState();
    waitsRising(state, [{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5) }]);
    expect(
      waitsRising(state, [{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(9) }]),
      'the same task, raised again, is news',
    ).toEqual([{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', more: 0 }]);
  });

  /// **A re-raise is a fresh identity even with the same wait start**: the
  /// orchestrator stamps a new `raised_at`, and the new moment is news.
  it('a re-raise with the same at and a new raised_at is news', () => {
    const state = askState();
    waitsRising(state, [
      { slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5), raised_at: at(6) },
    ]);
    expect(
      waitsRising(state, [
        { slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5), raised_at: at(7) },
      ]),
      'the same wait start with a new raise stamp is news',
    ).toEqual([{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', more: 0 }]);
  });

  /// **The same raised stamp stays quiet across re-reads and a restart**:
  /// the identity is task data, so a new page launch seeds it silently and a
  /// later read of the same raise announces nothing.
  it('the same raised_at is not news across reads or a restart', () => {
    const state = askState();
    const wait = {
      slot: ORCHESTRATOR,
      task: 't1',
      words: 'sign this off',
      at: at(5),
      raised_at: at(6),
    };
    waitsRising(state, [wait]);
    expect(waitsRising(state, [wait]), 'a re-read is the same raise').toEqual([]);
    const restarted = askState();
    expect(waitsRising(restarted, [wait]), 'a launch seeds the open wait silently').toEqual([]);
    expect(
      waitsRising(restarted, [wait]),
      'the same raised stamp after the restart is not news',
    ).toEqual([]);
  });

  /// **An older server without `raised_at` keeps the wait-start identity**:
  /// absence and null both fall back to `at`, and a later start is still news.
  it('an older server without raised_at keeps the at identity', () => {
    const state = askState();
    waitsRising(state, [{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5) }]);
    expect(
      waitsRising(state, [
        { slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5), raised_at: null },
      ]),
      'null falls back to the same wait start',
    ).toEqual([]);
    expect(
      waitsRising(state, [{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(9) }]),
      'a later wait start is news on an older server',
    ).toEqual([{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', more: 0 }]);
  });

  /// **The launch seeds a re-raised wait silently too**: first-read seeding
  /// is unchanged by the field.
  it('the first read still seeds silently with raised_at present', () => {
    const state = askState();
    const wait = {
      slot: ORCHESTRATOR,
      task: 't1',
      words: 'sign this off',
      at: at(5),
      raised_at: at(6),
    };
    expect(waitsRising(state, [wait]), 'the launch announces nothing').toEqual([]);
    expect(waitsRising(state, [wait]), 'and the next read agrees').toEqual([]);
  });

  /// **Two raises in one push are one notification**, naming the first ask
  /// and the count of the others raised with it - not one ping per row.
  it('collapses two raises in one push into one notice', () => {
    const state = askState();
    waitsRising(state, []);
    expect(
      waitsRising(state, [
        { slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5) },
        { slot: ORCHESTRATOR, task: 't2', words: 'look at this', at: at(9) },
      ]),
      'one notice, and the first ask is the one it names',
    ).toEqual([{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', more: 1 }]);
  });

  /// **A wait has no focus exemption**, so the rule takes no shown seat at
  /// all: the app being frontmost does not mean its project is being looked
  /// at.
  it("announces a raise on the project's own orchestrator", () => {
    const state = askState();
    waitsRising(state, []);
    expect(
      waitsRising(state, [{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', at: at(5) }]),
    ).toEqual([{ slot: ORCHESTRATOR, task: 't1', words: 'sign this off', more: 0 }]);
  });
});

describe('a cold start from a notification', () => {
  /** A page that believes it has a shell, and the shell's own answer. */
  function shellAnswers(answer: unknown): ReturnType<typeof vi.fn> {
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {}, configurable: true });
    const invoke = vi.fn(() => Promise.resolve(answer));
    vi.doMock('@tauri-apps/api/core', () => ({ invoke }));
    return invoke;
  }

  afterEach(() => {
    Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
    vi.doUnmock('@tauri-apps/api/core');
  });

  /// **The tap's seat is the shell's to answer**: the platform read the
  /// launch intent before this page existed, so the page asks once.
  it('asks the shell for the seat the tap named', async () => {
    vi.resetModules();
    const invoke = shellAnswers(OTHER);
    const fresh = await import('./platform');
    expect(await fresh.platform().takeLaunchRoute()).toEqual({ name: 'session', slot: OTHER });
    expect(invoke).toHaveBeenCalledWith('client_tap_seat');
  });

  /// **A wait's cold start opens its board**, not the seat's chat: the shell
  /// remembers the target beside the seat, and the page routes on it.
  it('opens the board when the tap named a wait', async () => {
    vi.resetModules();
    shellAnswers({ ...OTHER, board: true });
    const fresh = await import('./platform');
    expect(await fresh.platform().takeLaunchRoute()).toEqual({
      name: 'board',
      org: OTHER.org,
      project: OTHER.project,
    });
  });

  /// **A click's route follows the target**: a wait's notification opens its
  /// project's board, an ask's opens the seat.
  it('routes a clicked notification by its target', async () => {
    vi.resetModules();
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {}, configurable: true });
    const invoke = vi.fn((command: string, _args?: unknown) =>
      Promise.resolve(command === 'client_notifications_epoch' ? 7 : null),
    );
    vi.doMock('@tauri-apps/api/core', () => ({ invoke }));
    const handlers: ((event: { payload: unknown }) => void)[] = [];
    const names: string[] = [];
    const releaseRef: { current: null | (() => void) } = { current: null };
    const gate = new Promise<void>((resolve) => {
      releaseRef.current = resolve;
    });
    vi.doMock('@tauri-apps/api/event', () => ({
      listen: (name: string, fn: (event: { payload: unknown }) => void) => {
        names.push(name);
        handlers.push(fn);
        return gate.then(() => () => undefined);
      },
      emit: () => Promise.resolve(),
    }));
    const fresh = await import('./platform');
    const routes = await import('./routes');
    const stop = fresh.platform().onNotificationRoute((route) => routes.goTo(route));
    await Promise.resolve();
    await Promise.resolve();
    expect(names, 'the listener names the notification event').toEqual(['client://notification']);
    expect(
      invoke.mock.calls.some(([command]) => command === 'client_notifications_ready'),
      'the shell is not told before the listener attaches',
    ).toBe(false);
    releaseRef.current?.();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(invoke, 'the shell is asked for the current epoch').toHaveBeenCalledWith(
      'client_notifications_epoch',
    );
    expect(invoke, 'the shell is told only after the listener attaches').toHaveBeenCalledWith(
      'client_notifications_ready',
      { listening: true, epoch: 7 },
    );
    const handler = handlers[0];
    if (handler === undefined) throw new Error('the click listener was not registered');
    handler({ payload: { ...OTHER, board: true } });
    expect(get(routes.currentRoute), 'a wait opens its board').toEqual({
      name: 'board',
      org: OTHER.org,
      project: OTHER.project,
    });
    handler({ payload: { ...OTHER, board: false, notice_id: 42 } });
    expect(get(routes.currentRoute), 'an ask opens its seat').toEqual({
      name: 'session',
      slot: OTHER,
    });
    await Promise.resolve();
    expect(invoke, 'a routed click is acknowledged with its notification id').toHaveBeenCalledWith(
      'client_notification_received',
      { id: 42, epoch: 7 },
    );
    stop();
    expect(
      invoke,
      'a torn-down listener is announced synchronously in the same task',
    ).toHaveBeenLastCalledWith('client_notifications_ready', { listening: false, epoch: 7 });
    vi.doUnmock('@tauri-apps/api/event');
  });

  /// **The old listener is torn down before the next subscription reads its
  /// epoch**: a subscription mounted straight after a stop in the same task
  /// mints its own epoch, and the shell needs the teardown to land first so
  /// the new listener's ready is not left behind it.
  it('a new subscription reads its epoch after the old listener teardown is sent', async () => {
    vi.resetModules();
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {}, configurable: true });
    const events: string[] = [];
    let epochCalls = 0;
    const invoke = vi.fn((command: string, args?: unknown) => {
      if (command === 'client_notifications_epoch') {
        const value = epochCalls === 0 ? 7 : 8;
        epochCalls += 1;
        events.push(`epoch:${String(value)}`);
        return Promise.resolve(value);
      }
      if (command === 'client_notifications_ready') {
        const { listening, epoch } = args as { listening: boolean; epoch: number };
        events.push(`ready:${String(listening)}:${String(epoch)}`);
      }
      return Promise.resolve(null);
    });
    vi.doMock('@tauri-apps/api/core', () => ({ invoke }));
    vi.doMock('@tauri-apps/api/event', () => ({
      listen: () => Promise.resolve(() => undefined),
      emit: () => Promise.resolve(),
    }));
    const fresh = await import('./platform');
    const first = fresh.platform().onNotificationRoute(() => undefined);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    first();
    const second = fresh.platform().onNotificationRoute(() => undefined);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    expect(events, 'the teardown lands between the old and new subscription epochs').toEqual([
      'epoch:7',
      'ready:true:7',
      'ready:false:7',
      'epoch:8',
      'ready:true:8',
    ]);
    second();
    vi.doUnmock('@tauri-apps/api/event');
  });

  /// **A stop that lands before the epoch resolves still tears down once it
  /// does**: the shell matches epochs, so a deferred teardown announces the
  /// resolved epoch instead of dropping the stop.
  it('sends the teardown once a deferred epoch resolves after an early stop', async () => {
    vi.resetModules();
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {}, configurable: true });
    let settle: (epoch: number) => void = () => undefined;
    const deferred = new Promise<number>((resolve) => {
      settle = resolve;
    });
    let unlistens = 0;
    const invoke = vi.fn((command: string, _args?: unknown) =>
      command === 'client_notifications_epoch' ? deferred : Promise.resolve(null),
    );
    vi.doMock('@tauri-apps/api/core', () => ({ invoke }));
    vi.doMock('@tauri-apps/api/event', () => ({
      listen: () =>
        Promise.resolve(() => {
          unlistens += 1;
        }),
      emit: () => Promise.resolve(),
    }));
    const fresh = await import('./platform');
    const stop = fresh.platform().onNotificationRoute(() => undefined);
    stop();
    settle(7);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    const teardowns = invoke.mock.calls.filter(
      ([command]) => command === 'client_notifications_ready',
    );
    expect(teardowns.length, 'the deferred epoch sends one teardown').toBe(1);
    expect(teardowns[0]?.[1], 'and names the resolved epoch').toEqual({
      listening: false,
      epoch: 7,
    });
    expect(unlistens, 'an early stop releases the registered listener').toBe(1);
    vi.doUnmock('@tauri-apps/api/event');
  });

  /// **A listener the person stopped is never announced ready when its
  /// deferred epoch resolves**: the ready acknowledgement follows the epoch,
  /// and a stop that lands in between marks the listener closed so the late
  /// epoch cannot arm a disarmed page.
  it('does not announce a stopped listener as ready when its epoch resolves after the stop', async () => {
    vi.resetModules();
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {}, configurable: true });
    let settle: (epoch: number) => void = () => undefined;
    const deferred = new Promise<number>((resolve) => {
      settle = resolve;
    });
    let unlistens = 0;
    const invoke = vi.fn((command: string, _args?: unknown) =>
      command === 'client_notifications_epoch' ? deferred : Promise.resolve(null),
    );
    vi.doMock('@tauri-apps/api/core', () => ({ invoke }));
    vi.doMock('@tauri-apps/api/event', () => ({
      listen: () =>
        Promise.resolve(() => {
          unlistens += 1;
        }),
      emit: () => Promise.resolve(),
    }));
    const fresh = await import('./platform');
    const stop = fresh.platform().onNotificationRoute(() => undefined);
    await Promise.resolve();
    await Promise.resolve();
    expect(
      invoke.mock.calls.some(([command]) => command === 'client_notifications_ready'),
      'the listener waits on the deferred epoch',
    ).toBe(false);
    stop();
    settle(7);
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    await Promise.resolve();
    const readies = invoke.mock.calls.filter(
      ([command]) => command === 'client_notifications_ready',
    );
    expect(readies, 'a stopped listener announces its teardown alone').toEqual([
      ['client_notifications_ready', { listening: false, epoch: 7 }],
    ]);
    expect(unlistens, 'the stop releases the registered listener').toBe(1);
    vi.doUnmock('@tauri-apps/api/event');
  });

  /// **A listener that failed to register is never announced ready**: a
  /// queued click must wait for the next page instead of draining into one
  /// with no listener.
  it('does not announce a listener that failed to attach', async () => {
    vi.resetModules();
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {}, configurable: true });
    const invoke = vi.fn((command: string, _args?: unknown) =>
      Promise.resolve(command === 'client_notifications_epoch' ? 7 : null),
    );
    vi.doMock('@tauri-apps/api/core', () => ({ invoke }));
    vi.doMock('@tauri-apps/api/event', () => ({
      listen: () => Promise.reject(new Error('the event plugin refused')),
      emit: () => Promise.resolve(),
    }));
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    const fresh = await import('./platform');
    fresh.platform().onNotificationRoute(() => undefined);
    await Promise.resolve();
    await Promise.resolve();
    expect(
      invoke.mock.calls.some(([command]) => command === 'client_notifications_ready'),
      'a failed listener is never announced ready',
    ).toBe(false);
    expect(warned, 'the failed listener is reported').toHaveBeenCalled();
    warned.mockRestore();
    vi.doUnmock('@tauri-apps/api/event');
  });

  /// **An epoch that could not be read is never guessed at.** The shell
  /// matches an epoch against its own counter, so a made-up 0 lets a stale
  /// page disarm a reloaded one; the failed read is reported and the page
  /// announces nothing - neither ready, nor teardown, nor a route - to it.
  it('announces nothing when the notification epoch could not be read', async () => {
    for (const answer of [
      () => Promise.reject(new Error('the epoch command is not there')),
      () => Promise.resolve('not a number'),
    ]) {
      vi.resetModules();
      Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {}, configurable: true });
      const invoke = vi.fn((command: string, _args?: unknown) =>
        command === 'client_notifications_epoch' ? answer() : Promise.resolve(null),
      );
      vi.doMock('@tauri-apps/api/core', () => ({ invoke }));
      const handlers: ((event: { payload: unknown }) => void)[] = [];
      vi.doMock('@tauri-apps/api/event', () => ({
        listen: (_name: string, fn: (event: { payload: unknown }) => void) => {
          handlers.push(fn);
          return Promise.resolve(() => undefined);
        },
        emit: () => Promise.resolve(),
      }));
      const warned = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
      const fresh = await import('./platform');
      const stop = fresh.platform().onNotificationRoute(() => undefined);
      await Promise.resolve();
      await Promise.resolve();
      await Promise.resolve();
      const handler = handlers[0];
      if (handler === undefined) throw new Error('the click listener was not registered');
      handler({ payload: { ...OTHER, notice_id: 42 } });
      await Promise.resolve();
      await Promise.resolve();
      stop();
      await Promise.resolve();
      await Promise.resolve();
      expect(warned, 'the failed epoch read is reported').toHaveBeenCalled();
      expect(
        invoke.mock.calls.some(([command]) => command === 'client_notifications_ready'),
        'a listener with an unknown epoch is never announced',
      ).toBe(false);
      expect(
        invoke.mock.calls.some(([command]) => command === 'client_notification_received'),
        'a route with an unknown epoch is never acknowledged',
      ).toBe(false);
      warned.mockRestore();
      vi.doUnmock('@tauri-apps/api/event');
    }
  });

  /// A launch no notification opened names nothing, and the page routes as
  /// it always did.
  it('names nothing when no tap launched the app', async () => {
    vi.resetModules();
    shellAnswers(null);
    const fresh = await import('./platform');
    expect(await fresh.platform().takeLaunchRoute()).toBeNull();
  });

  /// **A shell that cannot answer is still a launch**: the page carries on as
  /// if no tap opened it, rather than holding the launch on the command.
  it('answers nothing when the shell refuses the ask', async () => {
    vi.resetModules();
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {}, configurable: true });
    const invoke = vi.fn(() => Promise.reject(new Error('the command is not there')));
    vi.doMock('@tauri-apps/api/core', () => ({ invoke }));
    const warned = vi.spyOn(console, 'warn').mockImplementation(() => undefined);
    const fresh = await import('./platform');
    expect(await fresh.platform().takeLaunchRoute(), 'a refused ask names no seat').toBeNull();
    expect(warned, 'and the refusal is not silent').toHaveBeenCalled();
  });

  /// A page with no shell has no launch intent to be woken by.
  it('names nothing on a page with no shell', async () => {
    vi.resetModules();
    const invoke = vi.fn();
    vi.doMock('@tauri-apps/api/core', () => ({ invoke }));
    const fresh = await import('./platform');
    expect(await fresh.platform().takeLaunchRoute(), 'a page with no shell has no seat').toBeNull();
    expect(invoke, 'a page with no shell asked nothing').not.toHaveBeenCalled();
  });
});

describe('delivering an ask', () => {
  /// **The permission is asked from a user gesture**, because a browser that
  /// wants activation (Safari, Firefox) refuses the request made from an ask
  /// alone and nothing would ever show.
  it('asks for permission on the first gesture, not at the ask', async () => {
    vi.resetModules();
    const requestPermission = vi.fn(() => Promise.resolve('granted' as const));
    const shown = vi.fn();
    class Note {
      static permission: NotificationPermission = 'default';
      static requestPermission = requestPermission;
      onclick: (() => void) | null = null;
      constructor() {
        shown();
      }
      close(): void {}
    }
    vi.stubGlobal('Notification', Note);
    const fresh = await import('./notify');
    fresh.deliverAsk({ slot: OTHER, kind: 'question' });
    expect(requestPermission, 'an ask alone cannot prompt').not.toHaveBeenCalled();
    expect(shown, 'and nothing is shown before permission').not.toHaveBeenCalled();

    window.dispatchEvent(new Event('pointerdown'));
    await vi.waitFor(() => expect(shown).toHaveBeenCalledTimes(1));
    expect(requestPermission).toHaveBeenCalledTimes(1);
  });

  /// **A denied permission is respected silently**: no prompt, no notification.
  it('shows nothing when the permission was refused', async () => {
    vi.resetModules();
    const requestPermission = vi.fn(() => Promise.resolve('denied' as const));
    const shown = vi.fn();
    class Note {
      static permission: NotificationPermission = 'denied';
      static requestPermission = requestPermission;
      constructor() {
        shown();
      }
      close(): void {}
    }
    vi.stubGlobal('Notification', Note);
    const fresh = await import('./notify');
    fresh.deliverAsk({ slot: OTHER, kind: 'permission' });
    window.dispatchEvent(new Event('pointerdown'));
    expect(shown, 'a refusal shows nothing').not.toHaveBeenCalled();
    expect(requestPermission, 'and never nags').not.toHaveBeenCalled();
  });

  /// **A request that was no answer latches nothing, and keeps the ask**: the
  /// next gesture may ask again and still has something to show. A queue
  /// emptied before the answer arrives loses the ask a denial never refused.
  it('keeps a held ask for the next gesture that can ask', async () => {
    vi.resetModules();
    const requestPermission = vi
      .fn()
      .mockResolvedValueOnce('default' as const)
      .mockResolvedValueOnce('granted' as const);
    const shown = vi.fn();
    class Note {
      static permission: NotificationPermission = 'default';
      static requestPermission = requestPermission;
      onclick: (() => void) | null = null;
      constructor() {
        shown();
      }
      close(): void {}
    }
    vi.stubGlobal('Notification', Note);
    const fresh = await import('./notify');
    fresh.deliverAsk({ slot: OTHER, kind: 'question' });

    window.dispatchEvent(new Event('pointerdown'));
    await vi.waitFor(() => expect(requestPermission).toHaveBeenCalledTimes(1));
    expect(shown, 'no answer shows nothing').not.toHaveBeenCalled();

    window.dispatchEvent(new Event('keydown'));
    await vi.waitFor(() => expect(shown, 'the held ask is still there').toHaveBeenCalledTimes(1));
    expect(requestPermission, 'the next gesture asks again').toHaveBeenCalledTimes(2);
  });

  /// **A refusal latches for the asks already held.** Browsers never prompt
  /// again after a block, so the held queue is dropped and no later gesture
  /// asks - the alternative is an unbounded no-op loop on every gesture.
  it('drops the held asks and stops asking after a refusal', async () => {
    vi.resetModules();
    const requestPermission = vi.fn(() => Promise.resolve('denied' as const));
    const shown = vi.fn();
    class Note {
      static permission: NotificationPermission = 'default';
      static requestPermission = requestPermission;
      onclick: (() => void) | null = null;
      constructor() {
        shown();
      }
      close(): void {}
    }
    vi.stubGlobal('Notification', Note);
    const fresh = await import('./notify');
    fresh.deliverAsk({ slot: OTHER, kind: 'question' });
    fresh.deliverAsk({ slot: ORCHESTRATOR, kind: 'permission' });

    window.dispatchEvent(new Event('pointerdown'));
    await vi.waitFor(() => expect(requestPermission).toHaveBeenCalledTimes(1));
    expect(shown, 'a refusal shows nothing').not.toHaveBeenCalled();

    window.dispatchEvent(new Event('keydown'));
    window.dispatchEvent(new Event('pointerdown'));
    await Promise.resolve();
    expect(requestPermission, 'a refusal is never asked again').toHaveBeenCalledTimes(1);
    expect(shown, 'and the asks held at refusal are dropped').not.toHaveBeenCalled();
  });

  /// **The words name the seat and every ask**, and an orchestrator's title is the
  /// project alone - the same seat a page title spells.
  it('names the seat and the ask in the notification', () => {
    expect(askWords({ slot: ORCHESTRATOR, kind: 'question' })).toEqual({
      title: 'forge \u{b7} forge',
      body: 'a question is waiting',
    });
    const cases: [PendingKind, string][] = [
      ['question', 'a question is waiting'],
      ['permission', 'a permission prompt is waiting'],
      ['slack_draft', 'a Slack draft is waiting'],
      ['browser_hand_off', 'the browser hand-off is waiting'],
      ['terminal_hand_off', 'a terminal hand-off is waiting'],
      ['document_hand_off', 'a document hand-off is waiting'],
      ['settings_write', 'a settings write is waiting'],
      ['vault', 'a vault call is waiting'],
    ];
    for (const [kind, body] of cases) {
      expect(askWords({ slot: OTHER, kind })).toEqual({
        title: 'forge \u{b7} forge \u{b7} thread',
        body,
      });
    }
  });

  /// **A click opens the seat**, which is the only reason the notification is
  /// worth raising on a page.
  it('opens the seat when the notification is clicked', async () => {
    vi.resetModules();
    const shown: { onclick: (() => void) | null }[] = [];
    class Note {
      static permission: NotificationPermission = 'granted';
      static requestPermission = vi.fn(() => Promise.resolve('granted' as const));
      onclick: (() => void) | null = null;
      constructor(
        public title: string,
        public options: { body: string; tag: string },
      ) {
        shown.push(this);
      }
      close(): void {}
    }
    vi.stubGlobal('Notification', Note);
    // jsdom leaves `focus` unimplemented and logs on every call.
    vi.spyOn(window, 'focus').mockImplementation(() => undefined);
    const fresh = await import('./notify');
    // The reset registry's own route store is the one this module writes.
    const routes = await import('./routes');
    fresh.deliverAsk({ slot: OTHER, kind: 'question' });
    const [note] = shown;
    if (note === undefined) throw new Error('no notification was shown');
    note.onclick?.();
    expect(get(routes.currentRoute)).toEqual({ name: 'session', slot: OTHER });
  });

  /// **A wait's click opens its board, not the seat.** A wait raised by a
  /// since-gone thread has no seat page to land on, and the popover's card
  /// goes to the board too. The tag keeps an ask and a wait on one seat
  /// apart, so either can replace only its own.
  it('opens the board for a wait, under its own tag', async () => {
    vi.resetModules();
    const shown: { onclick: (() => void) | null; options: { tag: string } }[] = [];
    class Note {
      static permission: NotificationPermission = 'granted';
      static requestPermission = vi.fn(() => Promise.resolve('granted' as const));
      onclick: (() => void) | null = null;
      constructor(
        _title: string,
        public options: { body: string; tag: string },
      ) {
        shown.push(this);
      }
      close(): void {}
    }
    vi.stubGlobal('Notification', Note);
    vi.spyOn(window, 'focus').mockImplementation(() => undefined);
    const fresh = await import('./notify');
    const routes = await import('./routes');
    fresh.deliverAsk({ slot: OTHER, kind: 'question' });
    fresh.deliverWait({ slot: OTHER, task: 't1', words: 'sign this off', more: 0 });
    expect(
      shown.map((note) => note.options.tag),
      'an ask and a wait on one seat carry their own tags',
    ).toEqual([
      'ask:session:Busytools\u0000forge\u0000thread',
      'wait:session:Busytools\u0000forge\u0000thread',
    ]);
    shown[1]?.onclick?.();
    expect(get(routes.currentRoute), 'a wait opens its board').toEqual({
      name: 'board',
      org: 'Busytools',
      project: 'forge',
    });
  });

  /// **The page rule runs on every client; the active platform delivers it.**
  it('delivers an ask through the shell where there is one', async () => {
    vi.resetModules();
    Object.defineProperty(window, '__TAURI_INTERNALS__', { value: {}, configurable: true });
    const invoke = vi.fn(() => Promise.resolve(null));
    vi.doMock('@tauri-apps/api/core', () => ({ invoke }));
    try {
      const fresh = await import('./notify');
      fresh.deliverAsk({ slot: OTHER, kind: 'question' });
      await vi.waitFor(() =>
        expect(invoke).toHaveBeenCalledWith('client_notify', {
          seat: OTHER,
          notice: { kind: 'ask', ask: 'question' },
        }),
      );
    } finally {
      Reflect.deleteProperty(window, '__TAURI_INTERNALS__');
      vi.doUnmock('@tauri-apps/api/core');
    }
  });
});
