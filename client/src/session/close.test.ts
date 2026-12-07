// @vitest-environment jsdom
import { beforeEach, describe, expect, it, vi } from 'vitest';

import { homeWire } from '../dev/fixture.data';
import type { ServerMessage } from '../protocol';
import type { AgentRow, HomeWire } from '../wire/home';
import type { SessionSlot } from '../wire/types';
import {
  closeCommand,
  closeLanding,
  closeSeat,
  closingSeat,
  forgetClosed,
  removedLanding,
  removedSeat,
  watchReleases,
  watchRemovals,
} from './close';

/**
 * The close chip's two questions, apart from the markup that asks them: what
 * a row's close sends, and where the reader lands afterwards. Both are
 * rail rules, so they are asserted against the rail's own order.
 */

const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
const W1: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w1' };
const W2: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'w2' };

/** One row, in the fixture's own shape. */
function agent(slot: SessionSlot): AgentRow {
  const template = homeWire.agents[0];
  if (template === undefined) throw new Error('the fixture holds no agent');
  return { ...template, slot, label: slot.label, lifecycle: 'Running' };
}

/** One row in the state named. */
function agentIn(slot: SessionSlot, lifecycle: AgentRow['lifecycle']): AgentRow {
  return { ...agent(slot), lifecycle };
}

/** The fixture's home with exactly the rows named. */
function home(...slots: SessionSlot[]): HomeWire {
  return { ...homeWire, agents: slots.map(agent) };
}

/**
 * The fixture's home with these projects declared and these rows on them.
 *
 * More than one project is what tells the landing's orchestrator preference apart
 * from its walk: with a single project both answer the same row.
 */
function ground(projects: string[], ...slots: SessionSlot[]): HomeWire {
  const template = homeWire.projects[0];
  if (template === undefined) throw new Error('the fixture holds no project');
  return {
    ...homeWire,
    projects: projects.map((name) => ({
      ...template,
      project: { ...template.project, name, key: `key-${name}` },
    })),
    agents: slots.map(agent),
  };
}

beforeEach(() => {
  // The closed-seat marks are module state; an empty roster forgets all of
  // them, which the production function does on its own terms.
  forgetClosed({ ...homeWire, agents: [] });
});

describe("what a row's close sends", () => {
  it('closes a thread with close_thread, under the project key the rail holds', () => {
    expect(closeCommand(home(ORCHESTRATOR, W1), W1)).toEqual({
      close_thread: { project_key: '<fixture>-proj', label: 'w1' },
    });
  });

  /**
   * The orchestrator's command on a thread slot only releases the session and
   * leaves the thread's row reading Running, which is why a thread's row may not
   * send it.
   */
  it('closes an orchestrator with close_session, on the slot itself', () => {
    expect(closeCommand(home(ORCHESTRATOR, W1), ORCHESTRATOR)).toEqual({
      close_session: { session_key: ORCHESTRATOR },
    });
  });

  it('has no command for a seat whose project this roster does not name', () => {
    const elsewhere: SessionSlot = { org: 'TestOrg', project: 'gone', label: 'w1' };
    expect(closeCommand(home(ORCHESTRATOR), elsewhere)).toBeNull();
  });
});

describe('where a close lands the reader', () => {
  it("lands a thread's close on its orchestrator, the seat that owns it", () => {
    expect(closeLanding(home(ORCHESTRATOR, W1), W1)).toEqual({
      name: 'session',
      slot: ORCHESTRATOR,
    });
  });

  /**
   * **An orchestrator's close takes its whole project with it** (#1703): the
   * core cascades `close_session` to the project's live threads, so every seat
   * this roster still names there is closing - offering one landed the
   * reader on a session-less seat and drew the refusal before anything else
   * happened (the maintainer's live find). The close marks the project's seats, and the
   * landing reads the rail's own order from the top: the first live row
   * outside the closing project, not the adjacent walk's pick.
   */
  it("lands an orchestrator's close on the first live row outside its project", () => {
    const held = ground(['proj', 'other'], ORCHESTRATOR, W1, OTHER_ORCHESTRATOR, OTHER_W1);
    const { open, dispatch } = connection();
    history.replaceState(null, '', '/session/TestOrg/proj/orchestrator');
    expect(closeSeat(open, held, ORCHESTRATOR, ORCHESTRATOR)).toBe(true);
    expect(dispatch).toHaveBeenCalledWith(
      { close_session: { session_key: ORCHESTRATOR } },
      ORCHESTRATOR,
    );
    expect(location.pathname, 'the landing offered a seat of the closing project').toBe(
      '/session/TestOrg/other/orchestrator',
    );
  });

  it('reads the rail from the top, not the walk from the closed row', () => {
    // The closed orchestrator sits LAST: adjacent walking from it would wrap onto the
    // second project, and the landing must be the rail's first live row.
    const a: SessionSlot = { org: 'TestOrg', project: 'a', label: 'orchestrator' };
    const b: SessionSlot = { org: 'TestOrg', project: 'b', label: 'orchestrator' };
    const held = ground(['a', 'b', 'proj'], a, b, ORCHESTRATOR, W1);
    const { open } = connection();
    history.replaceState(null, '', '/session/TestOrg/proj/orchestrator');
    expect(closeSeat(open, held, ORCHESTRATOR, ORCHESTRATOR)).toBe(true);
    expect(
      location.pathname,
      "the landing was the walk's adjacent pick, not the rail's first live row",
    ).toBe('/session/TestOrg/a/orchestrator');
  });

  /**
   * The reader stands on another seat of the project being closed (#1703):
   * the marks must be in force wherever the close was clicked, because the
   * cascade's removals arrive whatever seat the reader is on - and a removal
   * that moves them must not land them on another seat of that same cascade.
   */
  it('never lands a cascade removal on the project that is closing', () => {
    const held = ground(['proj', 'other'], ORCHESTRATOR, W1, W2, OTHER_ORCHESTRATOR, OTHER_W1);
    const { open } = connection();
    history.replaceState(null, '', '/session/TestOrg/proj/w1');
    expect(closeSeat(open, held, ORCHESTRATOR, W1)).toBe(true);
    expect(location.pathname, 'a close elsewhere moved the reader').toBe(
      '/session/TestOrg/proj/w1',
    );
    expect(
      removedLanding(held, W1, ORCHESTRATOR),
      'the removal landed the reader on a seat of the closing project',
    ).toEqual({ name: 'session', slot: OTHER_ORCHESTRATOR });
  });

  /**
   * The walk is the one the view this client replaced made: forward to the
   * last row, then the rows before it in reverse - so closing the last row
   * lands on the one above it rather than falling past everything.
   */
  it('wraps: closing the last row lands on the row above it', () => {
    expect(closeLanding(home(W1, W2), W2)).toEqual({ name: 'session', slot: W1 });
  });

  it('lands on the home when no row is left behind it', () => {
    expect(closeLanding(home(ORCHESTRATOR), ORCHESTRATOR)).toEqual({ name: 'home' });
  });

  it('lands a thread with no orchestrator row on the next drawn row', () => {
    expect(closeLanding(home(W1, W2), W1)).toEqual({ name: 'session', slot: W2 });
  });
});

/** A connection whose dispatch is a mock the test can read back, and whose messages it can feed. */
function connection(send: (command: unknown) => unknown = () => null) {
  const dispatch = vi.fn(send);
  const listeners = new Set<(message: ServerMessage) => void>();
  const open = {
    dispatch,
    onMessage: (fn: (message: ServerMessage) => void) => {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
  } as unknown as Parameters<typeof closeSeat>[0];
  return {
    open,
    dispatch,
    deliver: (message: ServerMessage): void => {
      for (const listener of listeners) listener(message);
    },
  };
}

describe('closing a seat', () => {
  const command = { close_thread: { project_key: '<fixture>-proj', label: 'w1' } };

  it("sends the row's command and moves off the seat the reader was on", () => {
    history.replaceState(null, '', '/session/TestOrg/proj/w1');
    const { open, dispatch } = connection();
    expect(closeSeat(open, home(ORCHESTRATOR, W1), W1, W1)).toBe(true);
    expect(dispatch).toHaveBeenCalledWith(command, W1);
    expect(location.pathname, 'the reader was left on the seat that closed').toBe(
      '/session/TestOrg/proj/orchestrator',
    );
  });

  it('leaves the reader where they are when another row was closed', () => {
    history.replaceState(null, '', '/session/TestOrg/proj/w2');
    const { open, dispatch } = connection();
    expect(closeSeat(open, home(ORCHESTRATOR, W1, W2), W1, W2)).toBe(true);
    // The stale seat the reader is on, not the target: a refusal line draws
    // in the column on screen (the round-1 find), so the close hands over W2.
    expect(dispatch).toHaveBeenCalledWith(command, W2);
    expect(location.pathname, 'a close elsewhere moved the reader').toBe(
      '/session/TestOrg/proj/w2',
    );
  });

  /**
   * A socket that is closed throws rather than answering, and nothing went:
   * navigating would leave the reader on another seat with the seat they
   * asked to close still running.
   */
  it('does nothing at all when the command did not go', () => {
    history.replaceState(null, '', '/session/TestOrg/proj/w1');
    const { open } = connection(() => {
      throw new Error('the socket is closed');
    });
    expect(closeSeat(open, home(ORCHESTRATOR, W1), W1, W1)).toBe(false);
    expect(location.pathname, 'a close that never went moved the reader').toBe(
      '/session/TestOrg/proj/w1',
    );
  });

  /**
   * The reader's own sight of the close (#1712): the row says where the seat
   * is going while the mark is in force, and the mark goes the moment the
   * roster stops naming the seat.
   */
  it('marks the closed seat until the roster catches up, then lets it go', () => {
    const { open } = connection();
    expect(closingSeat(W1), 'a seat nobody closed read as closing').toBe(false);

    expect(closeSeat(open, home(ORCHESTRATOR, W1), W1, ORCHESTRATOR)).toBe(true);
    expect(closingSeat(W1), 'the closed row lost its mark').toBe(true);
    expect(closingSeat(ORCHESTRATOR), 'the close marked a seat it never touched').toBe(false);

    forgetClosed(home(ORCHESTRATOR));
    expect(closingSeat(W1), 'the mark outlived the roster catching up').toBe(false);

    // The production shape for a thread: its label stays in the roster and
    // lands there asleep rather than vanishing, so the mark drops on the
    // seat ARRIVING, not only on it going. (A closed orchestrator's mark goes by the
    // absent arm - the roster stops naming it.)
    const landed = connection();
    expect(closeSeat(landed.open, home(ORCHESTRATOR, W1), ORCHESTRATOR, ORCHESTRATOR)).toBe(true);
    forgetClosed({
      ...home(ORCHESTRATOR),
      agents: [agentIn(ORCHESTRATOR, 'Sleeping'), agentIn(W1, 'Sleeping')],
    });
    expect(closingSeat(ORCHESTRATOR), 'the mark outlived the orchestrator landing asleep').toBe(
      false,
    );
    expect(closingSeat(W1), 'and a thread that landed asleep kept its mark').toBe(false);

    // Logged out is the other way a seat arrives asleep.
    const out = connection();
    expect(closeSeat(out.open, home(ORCHESTRATOR, W1), W1, ORCHESTRATOR)).toBe(true);
    forgetClosed({
      ...home(ORCHESTRATOR),
      agents: [agent(ORCHESTRATOR), agentIn(W1, 'LoggedOut')],
    });
    expect(closingSeat(W1), 'a logged-out seat kept its mark').toBe(false);

    // **And a row whose session died is caught up too**: the roster keeps a
    // crashed seat's row - the failure is its durable trace - so a close
    // over one would hold the closing mark forever while the row draws its
    // own settled state.
    const crashed = connection();
    expect(closeSeat(crashed.open, home(ORCHESTRATOR, W1), W1, ORCHESTRATOR)).toBe(true);
    forgetClosed({ ...home(ORCHESTRATOR), agents: [agent(ORCHESTRATOR), agentIn(W1, 'Failed')] });
    expect(closingSeat(W1), 'a failed seat kept its closing mark').toBe(false);

    // An orchestrator's close cascades: every live row the project takes says it too.
    const cascaded = connection();
    expect(closeSeat(cascaded.open, home(ORCHESTRATOR, W1), ORCHESTRATOR, ORCHESTRATOR)).toBe(true);
    expect(closingSeat(W1), 'the cascade left a thread row reading live').toBe(true);
  });
});

/**
 * A failed orchestrator has no session behind it - a spawn that never came up, or a
 * session that died and nothing brought back: a landing on one would hand
 * the reader a page about to start the project they were leaving, so the
 * walk passes it like a sleeping row.
 */
describe('the walk passes a failed orchestrator', () => {
  it('never lands on a failed orchestrator', () => {
    const failed: HomeWire = { ...homeWire, agents: [agentIn(ORCHESTRATOR, 'Failed')] };

    expect(closeLanding(failed, W1), 'a close landed on the failed orchestrator').toEqual({
      name: 'home',
    });
    expect(
      removedLanding(failed, W1, ORCHESTRATOR),
      'a removal landed on the failed orchestrator',
    ).toEqual({
      name: 'home',
    });
  });
});

const OTHER_ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'other', label: 'orchestrator' };
const OTHER_W1: SessionSlot = { org: 'TestOrg', project: 'other', label: 'w1' };
const OTHER_W2: SessionSlot = { org: 'TestOrg', project: 'other', label: 'w2' };

describe('the walk is over seats with something behind them', () => {
  /**
   * A sleeping seat is a row the rail draws with nothing running behind it,
   * and landing on one draws a refusal - or, for an orchestrator the roster no
   * longer names, a page that starts the project. The candidate walk in the
   * view this client replaced could never hold such a row, so neither may
   * this one.
   */
  it('skips a sleeping row rather than hand the reader a seat with no session', () => {
    const held: HomeWire = { ...homeWire, agents: [agent(ORCHESTRATOR), agentIn(W1, 'Sleeping')] };
    expect(closeLanding(held, ORCHESTRATOR)).toEqual({ name: 'home' });
  });

  /**
   * The orchestrator preference and the walk answer differently once a second
   * project is on the rail: without the preference, closing this thread
   * walks onto the NEXT project's orchestrator.
   */
  it("prefers the closed thread's own orchestrator, not the walk's next row", () => {
    const held = ground(['proj', 'other'], ORCHESTRATOR, W1, OTHER_ORCHESTRATOR);
    expect(closeLanding(held, W1)).toEqual({ name: 'session', slot: ORCHESTRATOR });
  });

  /**
   * The direction, which only a middle row can tell: closing the second
   * project's thread - a project with no live orchestrator, so the walk answers -
   * has a live row after it and rows before it, and the walk goes FORWARD
   * first. (An orchestrator close would land on the rail's first live row, which is
   * the other describe's rule, not the walk's.)
   */
  it('walks forward from a middle row rather than back', () => {
    const held = ground(['proj', 'other'], W1, OTHER_W1, OTHER_W2);
    expect(closeLanding(held, OTHER_W1)).toEqual({ name: 'session', slot: OTHER_W2 });
  });
});

/** The update a removed thread arrives as. */
function removed(seat: SessionSlot, by: SessionSlot | null, action = 'removed'): ServerMessage {
  return {
    kind: 'update',
    update: { thread_status_changed: { action, status: { slot: seat, spawned_by: by } } },
  };
}

/** A release announcement, as the core sends it when a seat goes down. */
function releasing(seat: SessionSlot): ServerMessage {
  return { kind: 'update', update: { releasing: { key: seat } } };
}

describe('a seat released by another view', () => {
  /**
   * **The wire's own release is what a viewer hears when the close was made
   * somewhere else** (#1930): the row says where the seat is going from that
   * frame, exactly as it does for a close made here, and the mark retires the
   * same way - when the roster lands the seat asleep or stops naming it.
   */
  it('marks an announced seat, and hands it to the watcher', () => {
    const seen: SessionSlot[] = [];
    const { open, deliver } = connection();
    const stop = watchReleases(open, (seat) => seen.push(seat));

    deliver(releasing(W1));
    expect(closingSeat(W1), 'the announced seat is not drawn as closing').toBe(true);
    expect(seen, 'the release did not reach the watcher').toEqual([W1]);

    // The roster catching up is what takes the mark away, here as for a
    // close made in this view.
    forgetClosed({
      ...home(ORCHESTRATOR, W1),
      agents: [agent(ORCHESTRATOR), agentIn(W1, 'Sleeping')],
    });
    expect(closingSeat(W1), 'the mark outlived the roster landing the seat asleep').toBe(false);

    // And a frame that is not a release reaches nothing.
    deliver({ kind: 'update', update: { chat_appended: {} } });
    stop();
    deliver(releasing(W2));
    expect(closingSeat(W2), 'a frame reached a released watcher').toBe(false);
  });

  /**
   * **A released seat is not a landing.** The roster is a read that lags the
   * release, so it still names the seat as live for the seconds the teardown
   * takes - and a walk that consulted only the click's set offered that seat
   * to a reader moving off it: the released orchestrator back to itself, or a
   * thread onto the orchestrator next door. The page left there reads as "start this
   * project" once the roster catches up, which is a re-spawn.
   */
  it('never lands a reader on a seat the wire says is going', () => {
    // One project, so every landing has exactly one right answer: the orchestrator
    // is the only other live row, and a walk that may not use it must fall
    // through to the home rather than back onto it.
    const wire = ground(['proj'], ORCHESTRATOR, W1);
    const { open, deliver } = connection();
    const stop = watchReleases(open, () => {});
    try {
      deliver(releasing(ORCHESTRATOR));
      expect(
        removedLanding(wire, W1, ORCHESTRATOR),
        'a thread close landed the reader on the released orchestrator',
      ).toEqual({ name: 'home' });
      expect(
        removedLanding(wire, ORCHESTRATOR, null),
        'the released orchestrator landed the reader back on itself',
      ).toEqual({ name: 'session', slot: W1 });
    } finally {
      stop();
      forgetClosed({ ...homeWire, agents: [] });
    }
  });
});

describe('a seat removed under the reader', () => {
  it('reads the removed seat and the orchestrator that spawned it from the update', () => {
    expect(removedSeat(removed(W1, ORCHESTRATOR))).toEqual({ seat: W1, spawnedBy: ORCHESTRATOR });
    expect(
      removedSeat(removed(W1, ORCHESTRATOR, 'status_changed')),
      'a status change is not a removal',
    ).toBeNull();
    expect(removedSeat({ kind: 'update', update: { chat_appended: {} } })).toBeNull();
  });

  /**
   * The thread is not the last row and a second project is behind it, so the
   * walk and the orchestrator preference answer differently: the hop is what the
   * name claims, not the wrap.
   */
  it('lands a removed thread on its spawning orchestrator', () => {
    const held = ground(['proj', 'other'], ORCHESTRATOR, W1, OTHER_ORCHESTRATOR);
    expect(removedLanding(held, W1, ORCHESTRATOR)).toEqual({ name: 'session', slot: ORCHESTRATOR });
  });

  /**
   * The cascade: an orchestrator close removes the threads under it, and the orchestrator
   * itself is gone - so the redirect must fall past the seat that just
   * went rather than back onto it.
   */
  it('falls past an orchestrator this client has just closed', () => {
    const held = ground(['proj', 'other'], ORCHESTRATOR, W1, OTHER_ORCHESTRATOR);
    const { open } = connection();
    history.replaceState(null, '', '/session/TestOrg/proj/orchestrator');
    expect(closeSeat(open, held, ORCHESTRATOR, ORCHESTRATOR)).toBe(true);
    expect(removedLanding(held, W1, ORCHESTRATOR)).toEqual({
      name: 'session',
      slot: OTHER_ORCHESTRATOR,
    });
  });

  /**
   * The mark lasts only until the roster catches up. A project started
   * again later is not suppressed by a close from before, which is what
   * forgetting a seat the roster no longer names buys.
   */
  it('forgets a closed seat once the roster stops naming it', () => {
    const first = ground(['proj', 'other'], ORCHESTRATOR, W1, OTHER_ORCHESTRATOR);
    const caughtUp = ground(['proj', 'other'], W1, OTHER_ORCHESTRATOR);
    const restarted = ground(['proj', 'other'], ORCHESTRATOR, W1, OTHER_ORCHESTRATOR);
    const { open } = connection();
    history.replaceState(null, '', '/session/TestOrg/proj/orchestrator');
    expect(closeSeat(open, first, ORCHESTRATOR, ORCHESTRATOR)).toBe(true);
    expect(removedLanding(first, W1, ORCHESTRATOR), 'the mark was not in force').toEqual({
      name: 'session',
      slot: OTHER_ORCHESTRATOR,
    });

    forgetClosed(caughtUp);
    expect(
      removedLanding(restarted, W1, ORCHESTRATOR),
      'a project started again stayed suppressed',
    ).toEqual({ name: 'session', slot: ORCHESTRATOR });
  });

  it('hands each removal to the watcher, and nothing else', () => {
    const seen: Array<[SessionSlot, SessionSlot | null]> = [];
    const { open, deliver } = connection();
    const stop = watchRemovals(open, (seat, by) => seen.push([seat, by]));
    deliver(removed(W1, ORCHESTRATOR));
    deliver({ kind: 'update', update: { chat_appended: {} } });
    stop();
    deliver(removed(W2, ORCHESTRATOR));
    expect(seen).toEqual([[W1, ORCHESTRATOR]]);
  });
});
