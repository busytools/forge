/**
 * Closing a seat from the rail, and where the reader lands after it.
 *
 * The two gestures of the view this client replaced: a thread's row closed
 * that thread through `close_thread`, a project's row closed its orchestrator
 * through `close_session` (which the core cascades to the project's live
 * threads). The thread's command is not interchangeable with the
 * orchestrator's - on a thread's slot the orchestrator's command only
 * releases the session and leaves the row reading Running - so which one a
 * row sends is the row's own.
 *
 * And the other half that view had: a seat REMOVED under the reader - by a
 * cascade, by another view's despawn - is not somewhere to leave them, so
 * [`watchRemovals`] lands them the way its `ThreadStatusChanged` handler
 * did.
 */

import { SvelteSet } from 'svelte/reactivity';

import type { Command, ServerMessage } from '../protocol';
import { subjectKey } from '../protocol';
import { goTo, type Route } from '../routes';
import type { Connection } from '../socket';
import { report } from '../socket';
import type { HomeWire } from '../wire/home';
import type { SessionSlot } from '../wire/types';
import { railGroups } from './view';

/** A slot's own identity, which is how two seats are told apart here. */
function keyOf(slot: SessionSlot): string {
  return subjectKey({ session: slot });
}

/**
 * The seats this client has closed, until the roster catches up.
 *
 * The view this client replaced knew a closed seat was gone because it
 * dropped the bucket itself, in the same breath as the click; a client's
 * roster is a read that lands later, so for a moment a closed orchestrator
 * still reads as live and the cascade's removals would land the reader back
 * on it.
 *
 * **Reactive, because the rail draws the mark**: a row whose seat is closing
 * says so until the roster lands, so the set is read during render and has
 * to wake the row it changed.
 */
const closedHere = new SvelteSet<string>();

/**
 * The seats the CORE has announced a release for, until the roster catches
 * up.
 *
 * The set above covers a close made here, where the click is what starts it.
 * A close made from another view - a second client - has no click here, and
 * arrives as the core's own `Releasing` frame (#1930); it is the same
 * presentation, so it is the same mark, retiring the same way.
 */
const releasedHere = new SvelteSet<string>();

/**
 * Whether `slot` is closing - by this view's own click or by any other
 * view's, both until the roster catches up: the row says where the seat is
 * going rather than reading as still live.
 */
export function closingSeat(slot: SessionSlot): boolean {
  const key = keyOf(slot);
  return closedHere.has(key) || releasedHere.has(key);
}

/**
 * Forget the closed seats the roster has caught up with, so the set stays
 * small and a project started again later is not suppressed by an old mark.
 *
 * **Caught up means arrived, not only gone**: a closed thread's label stays
 * in the roster - it lands there asleep rather than vanishing - so the mark
 * has to drop when the seat reads asleep too, and a row that says "going to
 * sleep" goes as the row itself goes quiet. (A closed ORCHESTRATOR is the
 * other shape: `home.agents` stops naming it, so its mark goes by the first
 * arm.)
 *
 * **A failed row is caught up too**: a seat whose session died keeps its
 * roster row - the failure is the durable trace - so a close over one would
 * hold the closing mark forever while the row draws its own settled state.
 */
export function forgetClosed(home: HomeWire): void {
  const forget = (marks: SvelteSet<string>): void => {
    for (const key of marks) {
      const agent = home.agents.find((candidate) => keyOf(candidate.slot) === key);
      if (
        agent === undefined ||
        agent.lifecycle === 'Sleeping' ||
        agent.lifecycle === 'LoggedOut' ||
        agent.lifecycle === 'Failed'
      ) {
        marks.delete(key);
      }
    }
  };
  forget(closedHere);
  // The wire's marks retire on the same read: the roster landing a released
  // seat asleep is the same fact whether the click was here or elsewhere.
  forget(releasedHere);
}

/**
 * Whether a seat has a session behind it: named by the roster, awake, and
 * not one this view has closed or the core has announced a release for.
 *
 * A landing on a seat with nothing behind it is a failure twice over: the
 * page for such a seat draws a refusal, or - for an orchestrator the roster
 * no longer names - reads as "start this project" and spawns it, so what
 * looked like a close would have started something instead.
 *
 * **Both closing sets count, and the wire one is what makes a released
 * ORCHESTRATOR unreachable.** The roster is a read that lags the release, so
 * it still names the seat as live for the seconds the teardown takes;
 * consulting only the click's set sends the reader - off a thread, or off the
 * released orchestrator itself, which `removedLanding` prefers - onto a seat
 * that is going away, and the page left there re-spawns it once the roster
 * catches up.
 */
function behind(home: HomeWire, slot: SessionSlot): boolean {
  const key = keyOf(slot);
  if (closedHere.has(key) || releasedHere.has(key)) return false;
  return home.agents.some(
    (agent) =>
      keyOf(agent.slot) === key &&
      agent.lifecycle !== 'Sleeping' &&
      agent.lifecycle !== 'LoggedOut' &&
      // A failed orchestrator has no session behind it - a spawn that never
      // came up, or a session that died and nothing brought back - so
      // landing a close's walk on one would hand the reader a page that is
      // about to start the very project it was leaving.
      agent.lifecycle !== 'Failed',
  );
}

/** The command that closes `slot`, or `null` when this roster cannot address it. */
export function closeCommand(home: HomeWire, slot: SessionSlot): Command | null {
  if (slot.label === 'orchestrator') {
    return { close_session: { session_key: slot } };
  }
  const project = home.projects.find(
    (row) => row.project.org === slot.org && row.project.name === slot.project,
  );
  if (project === undefined) return null;
  return { close_thread: { project_key: project.project.key, label: slot.label } };
}

/** Every seat the rail draws that has a session behind it, in its drawn order. */
function liveSlots(home: HomeWire, slot: SessionSlot): SessionSlot[] {
  // The seat the rail marks affects nothing here - the groups, their order
  // and each project's rows come from the states and not from the mark.
  return railGroups(home, null, slot)
    .flatMap((group) =>
      group.projects.flatMap((project) => [
        project.row.slot,
        ...project.threads.map((row) => row.slot),
        ...project.sleeping.map((row) => row.slot),
      ]),
    )
    .filter((candidate) => behind(home, candidate));
}

/**
 * The next live row after `closed`: forward to the end, then the rows
 * before it in reverse - the walk the view this client replaced made - and
 * the home when no row is left.
 */
function walk(home: HomeWire, closed: SessionSlot): Route {
  const key = keyOf(closed);
  const drawn = liveSlots(home, closed);
  const at = drawn.findIndex((candidate) => keyOf(candidate) === key);
  const order = at === -1 ? drawn : [...drawn.slice(at + 1), ...drawn.slice(0, at).reverse()];
  const next = order.find((candidate) => keyOf(candidate) !== key);
  return next === undefined ? { name: 'home' } : { name: 'session', slot: next };
}

/**
 * Where the reader lands after closing `slot`, read from the marks in force.
 *
 * A thread's close lands on its orchestrator, the seat that owns it; one
 * with no live orchestrator lands on the walk's next live row, so a close
 * never hands the reader a seat with nothing behind it.
 *
 * **An orchestrator's close is read from the top of the rail.** The walk
 * starts a closed row it cannot find among the live ones at the rail's first
 * live row, and [`closeSeat`] has marked the whole closing project before
 * this runs (the cascade), so that first row is the first one outside the
 * close, and the home is the answer when none is left.
 */
export function closeLanding(home: HomeWire, slot: SessionSlot): Route {
  const orchestrator: SessionSlot = {
    org: slot.org,
    project: slot.project,
    label: 'orchestrator',
  };
  if (slot.label !== 'orchestrator' && behind(home, orchestrator)) {
    return { name: 'session', slot: orchestrator };
  }
  return walk(home, slot);
}

/**
 * Where the reader lands when `slot` is removed under them: its spawning
 * orchestrator when that still has a session behind it, else the walk's next
 * live row, else the home.
 *
 * The orchestrator is the first answer the view this client replaced gave
 * for a removed thread, and the walk is why it runs second - a cascade
 * removes an orchestrator and its threads together, so the orchestrator is
 * often the seat that just went.
 */
export function removedLanding(
  home: HomeWire,
  slot: SessionSlot,
  spawnedBy: SessionSlot | null,
): Route {
  const orchestrator = spawnedBy ?? { org: slot.org, project: slot.project, label: 'orchestrator' };
  if (behind(home, orchestrator)) return { name: 'session', slot: orchestrator };
  return walk(home, slot);
}

/** The seat a `thread_status_changed` update removed, and the orchestrator that
 *  spawned it. */
export function removedSeat(
  message: ServerMessage,
): { seat: SessionSlot; spawnedBy: SessionSlot | null } | null {
  if (message.kind !== 'update') return null;
  const update = message.update;
  if (typeof update === 'string') return null;
  const payload = update['thread_status_changed'];
  if (payload === null || typeof payload !== 'object') return null;
  const held = payload as { action?: unknown; status?: unknown };
  if (held.action !== 'removed') return null;
  const fields = (held.status ?? null) as Record<string, unknown> | null;
  if (fields === null) return null;
  const seat = asSlot(fields['slot']);
  if (seat === null) return null;
  return { seat, spawnedBy: asSlot(fields['spawned_by']) };
}

/** A field that is a session slot, or `null` for anything else. */
function asSlot(value: unknown): SessionSlot | null {
  if (value === null || typeof value !== 'object') return null;
  const fields = value as Record<string, unknown>;
  if (
    typeof fields['org'] !== 'string' ||
    typeof fields['project'] !== 'string' ||
    typeof fields['label'] !== 'string'
  ) {
    return null;
  }
  return { org: fields['org'], project: fields['project'], label: fields['label'] };
}

/**
 * Watch for seats the core removes under the reader.
 *
 * A close made here already lands the reader (`closeSeat`); this is the
 * other door - an orchestrator's cascade releasing the threads under it, a
 * despawn from another view, anything that takes the seat the page is
 * showing with no click here. The caller decides what to do with each
 * removal; what the view this client replaced did is [`removedLanding`].
 */
export function watchRemovals(
  connection: Connection,
  onRemoved: (seat: SessionSlot, spawnedBy: SessionSlot | null) => void,
): () => void {
  return connection.onMessage((message) => {
    const removed = removedSeat(message);
    if (removed !== null) onRemoved(removed.seat, removed.spawnedBy);
  });
}

/** The seat a `releasing` update takes down, or `null` for anything else. */
function releasedSeat(message: ServerMessage): SessionSlot | null {
  if (message.kind !== 'update') return null;
  const update = message.update;
  if (typeof update === 'string') return null;
  const payload = update['releasing'];
  if (payload === null || typeof payload !== 'object') return null;
  return asSlot((payload as Record<string, unknown>)['key']);
}

/**
 * Watch for seats the core announces a release for.
 *
 * The other door to [`watchRemovals`], and the earlier one: a close made here
 * sends this frame too, and one made from any other view sends it as the only
 * word before the seat is gone (#1930). Every release draws the mark - that
 * is this module's own job rather than the caller's - and the callback is
 * what the caller wants to do about it, the landing [`watchRemovals`] callers
 * already make.
 */
export function watchReleases(
  connection: Connection,
  onReleasing: (seat: SessionSlot) => void,
): () => void {
  return connection.onMessage((message) => {
    const seat = releasedSeat(message);
    if (seat === null) return;
    releasedHere.add(keyOf(seat));
    onReleasing(seat);
  });
}

/**
 * Close `slot` and, when the reader was on it, move them off it.
 *
 * Moving off is not a nicety: a closed orchestrator leaves the roster, and
 * an orchestrator seat absent from the roster is what the page reads as
 * "start this project" - staying on it would re-spawn the seat seconds after
 * closing it. A close elsewhere leaves the reader where they are, and one
 * that never went moves nobody.
 */
export function closeSeat(
  connection: Connection,
  home: HomeWire,
  slot: SessionSlot,
  current: SessionSlot,
): boolean {
  const command = closeCommand(home, slot);
  if (command === null) return false;
  try {
    // The seat the button was pressed in, not the one it targets: the rail's
    // close can name another project's seat, and the reader is looking at
    // `current`'s column.
    void connection.dispatch(command, current);
  } catch (error) {
    // A closed socket throws rather than answering, and nothing went.
    report('the close was not sent', error);
    return false;
  }
  // Marked before the landing: the walk must not offer the seat that is
  // being closed, whatever the roster still says about it.
  closedHere.add(keyOf(slot));
  // **An orchestrator's close takes its whole project with it** (#1703): the
  // core cascades `close_session` to the project's live threads, and marking
  // them here - not in the landing - is what also covers a reader standing
  // elsewhere in the project, whose move arrives through `removedLanding`.
  if (slot.label === 'orchestrator') {
    for (const agent of home.agents) {
      if (agent.slot.org !== slot.org || agent.slot.project !== slot.project) continue;
      if (agent.lifecycle === 'Sleeping' || agent.lifecycle === 'LoggedOut') continue;
      closedHere.add(keyOf(agent.slot));
    }
  }
  if (keyOf(current) === keyOf(slot)) {
    goTo(closeLanding(home, slot));
  }
  return true;
}
