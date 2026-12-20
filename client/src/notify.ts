/**
 * Notifications for asks a person cannot see.
 *
 * **The page runs the rule on every client**; the active platform delivers
 * the notice. A seat's pending kind, its `pending_seq`, and the server run's
 * `boot_id` are its identity. A re-read cannot change it and an answer cannot
 * fake it, so an ask is announced once and an answer that shrinks a batch
 * announces nothing.
 *
 * A decision wait on the task board is the second kind: its identity is the
 * task and the moment it was last raised (`raised_at` when the orchestrator
 * re-raised it, else the wait's start), and it notifies once per raise with
 * no focus exemption, because the app being frontmost does not mean the
 * project holding the wait is being looked at.
 */

import { orgOf } from './home/view';
import { platform } from './platform';
import { subjectKey } from './protocol';
import type { AgentRow, HomeWire, PendingKind, WireTime } from './wire/home';
import type { SessionSlot } from './wire/types';

/** One ask the person should hear about. */
export interface AskNotice {
  slot: SessionSlot;
  kind: PendingKind;
}

/** One decision wait as the notify rule reads it. */
export interface WaitRow {
  /** The seat that raised it. */
  slot: SessionSlot;
  /** The task's id: the wait's identity is the task plus `raised_at` when present, else `at`. */
  task: string;
  /** The ask's own words, verbatim. */
  words: string;
  /** When the wait began. */
  at?: WireTime;
  /** When the orchestrator last re-raised the wait; absent on an older server. */
  raised_at?: WireTime | null;
}

/** One decision wait that is news. */
export interface WaitNotice {
  slot: SessionSlot;
  task: string;
  words: string;
  /** The other raises the same read carries for this seat. */
  more: number;
}

/** What the page has announced: an ask identity per seat, and a wait's. */
export interface AskState {
  seen: Map<string, string>;
  /** The waits already announced, keyed by seat and task. */
  waitSeen: Map<string, string>;
  /** Whether a roster read has seeded each rule; they share a read, not a flag. */
  seeded: boolean;
  waitsSeeded: boolean;
}

/** Fresh state for one page's launch. */
export function askState(): AskState {
  return { seen: new Map(), waitSeen: new Map(), seeded: false, waitsSeeded: false };
}

/**
 * The asks a roster read raises.
 *
 * **A first read is the launch's own history**: it seeds the marks and
 * announces nothing, so a reload with three parked asks fires none.
 *
 * **Only announced asks are marked.** An ask that arrives while its seat is
 * on screen is left unmarked, so the read after the person looks away
 * announces it - an ask glanced at is not an ask answered.
 */
export function rising(
  state: AskState,
  boot: string,
  rows: AgentRow[],
  shown: SessionSlot | null,
  focused: boolean,
): AskNotice[] {
  const first = !state.seeded;
  state.seeded = true;
  const notices: AskNotice[] = [];
  const live = new Set<string>();
  const at = shown === null ? null : subjectKey({ session: shown });
  for (const row of rows) {
    if (row.pending === null) continue;
    const key = subjectKey({ session: row.slot });
    live.add(key);
    // **The server run scopes the number**: an ask's sequence restarts with
    // the process, so a mark from a previous run can never match this one's.
    const mark = `${boot}:${row.pending}:${row.pending_seq}`;
    if (state.seen.get(key) === mark) continue;
    if (first) {
      state.seen.set(key, mark);
      continue;
    }
    if (key === at && focused) continue;
    state.seen.set(key, mark);
    notices.push({ slot: row.slot, kind: row.pending });
  }
  // An answered ask leaves no mark, so the next one on that seat is news.
  for (const key of [...state.seen.keys()]) {
    if (!live.has(key)) state.seen.delete(key);
  }
  return notices;
}

/**
 * The decision waits one home read raises.
 *
 * **A wait is news once, and a launch is the launch's own history**: the
 * first read seeds and announces nothing, so a reload with three open waits
 * fires none. Its identity is the task and the moment it was last raised -
 * `raised_at` when the orchestrator re-raised the wait, else its start (`at`)
 * - task data, not a counter, so the server run is not part of it: a restart
 * leaves the same open waits the same, a re-raise is news, and an older
 * server without `raised_at` keeps the `at` identity.
 *
 * **A raise notifies whatever is on screen.** There is no shown-seat
 * exemption here, because the app being frontmost does not mean the project
 * holding the wait is being looked at.
 *
 * A read's waits are grouped by seat, and a seat's raises collapse into a
 * single notice naming the first and counting the others raised with it.
 */
export function waitsRising(state: AskState, rows: WaitRow[]): WaitNotice[] {
  const first = !state.waitsSeeded;
  state.waitsSeeded = true;
  const live = new Set<string>();
  const seats = new Map<string, { slot: SessionSlot; waits: WaitRow[] }>();
  for (const row of rows) {
    const seat = subjectKey({ session: row.slot });
    live.add(`${seat}:${row.task}`);
    const held = seats.get(seat);
    if (held === undefined) seats.set(seat, { slot: row.slot, waits: [row] });
    else held.waits.push(row);
  }
  const notices: WaitNotice[] = [];
  for (const { slot, waits } of seats.values()) {
    const fresh: WaitRow[] = [];
    for (const wait of waits) {
      const key = `${subjectKey({ session: slot })}:${wait.task}`;
      const shown = wait.raised_at ?? wait.at;
      const mark =
        shown === undefined || shown === null
          ? ''
          : `${shown.secs_since_epoch}.${shown.nanos_since_epoch}`;
      if (state.waitSeen.get(key) === mark) continue;
      state.waitSeen.set(key, mark);
      if (!first) fresh.push(wait);
    }
    const [head] = fresh;
    if (head !== undefined) {
      notices.push({ slot, task: head.task, words: head.words, more: fresh.length - 1 });
    }
  }
  // An answered wait leaves no mark, so the same task raised again is news.
  for (const key of [...state.waitSeen.keys()]) {
    if (!live.has(key)) state.waitSeen.delete(key);
  }
  return notices;
}

/** Every decision wait the home read carries, with the seat that raised it. */
export function waitRows(wire: HomeWire): WaitRow[] {
  return wire.fleet.flatMap((row) => {
    const org = orgOf(wire, row.project);
    return row.attention.map((wait) => ({
      slot: { org, project: row.project, label: wait.owner },
      task: wait.task,
      words: wait.words,
      at: wait.at,
      raised_at: wait.raised_at ?? null,
    }));
  });
}

/** Raise one ask's notification through the active platform. */
export function deliverAsk(notice: AskNotice): void {
  platform().notify(notice);
}

/** Raise one decision wait's notification through the active platform. */
export function deliverWait(notice: WaitNotice): void {
  platform().notify(notice);
}
