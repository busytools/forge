/**
 * The board's snapshot, as `crates/forge-server/src/transport/wire.rs` writes
 * it: ONE project's rows, schedules and connector sets (#2517, scoped per
 * project by #3384).
 *
 * **Its own subject, not the home's.** These three fields were most of a
 * ~708 KB home read, and a home read runs on every update that covers the
 * fleet; a page that draws none of them should not pay for them. The page and
 * the rail that do draw them subscribe to their own project's board, and the
 * snapshot carries exactly that project's entry.
 */

import type { SessionUpdate } from '../protocol';
import { rowFrom, type BoardRow, type CronEntry } from './home';
import { stable } from './stable';

/** A value that is an object and not an array: a record, as JSON writes one. */
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !Array.isArray(value);
}

/**
 * One project's identity, which is all a board row needs to place it. The
 * rest of the home's project view - its catalog `last_activity` (the newest
 * catalog session's time), accounts and paths - is not carried here: the
 * board neither hears nor draws it (#2517).
 */
interface ProjectBoardIdentity {
  org: string;
  name: string;
}

/** One row behind a digest count, so its line opens onto what it counts. */
export interface DeltaItemWire {
  id: string | null;
  subject: string;
  /** What happened to it, in the board's own words. */
  word: string;
  at: { secs_since_epoch: number; nanos_since_epoch: number };
}

/** What changed on the board since the person last looked. */
interface BoardDeltaWire {
  moved: number;
  landed: number;
  expired: number;
  merged: number;
  /** A payload older than these fields counts without items. */
  moved_items?: DeltaItemWire[];
  landed_items?: DeltaItemWire[];
  expired_items?: DeltaItemWire[];
  merged_items?: DeltaItemWire[];
  /** Why the archive half of the counts is missing; absent when it is whole. */
  refused?: string | null;
}

/**
 * The window's attention facts: when the board was last looked at and what
 * changed since. **No seat count and no action sample**: the window reads
 * changed work, not who acted.
 */
export interface AttentionWire {
  last_look: { secs_since_epoch: number; nanos_since_epoch: number } | null;
  checked_at: { secs_since_epoch: number; nanos_since_epoch: number } | null;
  delta: BoardDeltaWire;
}

/** One project's board detail. */
export interface ProjectBoardWire {
  project: ProjectBoardIdentity;
  /** The project's live rows, with the board's own facts on each. */
  rows: BoardRow[];
  /**
   * How many live rows the project holds, before the server's 100-row cap.
   *
   * `rows.length` may be smaller than this; the counts line draws the
   * difference so a truncated board says so rather than reading as complete.
   */
  rows_total: number;
  /**
   * Rows read whole on demand for the drawer, kept apart from the lanes.
   * **A closed row's detail answer lands here**: the bulk read and the lanes
   * carry live work only, but the archived shelf's subject opens that row's
   * page, and the page draws from this copy.
   */
  detail?: BoardRow[];
  crons: CronEntry[];
  /** The window's attention facts; a payload older than the field reads as
   *  unknown rather than as an empty board. */
  attention?: AttentionWire | null;
  /**
   * This project's connector subscriptions, one list per connector.
   *
   * Left `unknown` here like the home's own member and narrowed where it
   * enters: the sets are per project, so they ride the board rather than the
   * home's `connectors`, which carries the liveness facts alone.
   */
  connectors: unknown;
}

export interface BoardWire {
  projects: ProjectBoardWire[];
}

/** What the board store holds: the read, or the server's own refusal. */
export interface BoardRead {
  wire: BoardWire | null;
  refused: string | null;
  /**
   * When the drawn record was received, ms since the epoch: the instant the
   * server's worked time and ages were computed.
   *
   * **The page's clock moves the record's time-derived figures from here**
   * (`board/clock.ts`); absent on a fixture, where the record is drawn as of
   * now and nothing has elapsed.
   */
  readAt?: number;
  /**
   * The stream skipped a version, so one whole read is on its way.
   *
   * The record above is still drawn - a gap never blanks a page - and this is
   * what says the figures may be a beat behind.
   */
  resyncing?: boolean;
  /**
   * Patches the socket could not place, held for the page to say so.
   *
   * Rule 25: a frame this client cannot read is drawn as itself rather than
   * dropped, and the page's own line is where it is drawn.
   */
  heldPatches?: unknown[];
  /**
   * The read landed and this client could not draw it: its own state, not an
   * empty board.
   *
   * **A malformed record is a failure, not an empty fleet.** Drawing `[]` for
   * a record whose list is not a list says "this forge has no projects",
   * which is a claim the server never made (rule 25: a gap is visible).
   */
  failed?: string | null;
}

/**
 * Narrow the snapshot where it enters, so every union downstream is already
 * one of the values the board draws.
 *
 * `null` when the record is not the shape this client reads: the caller
 * draws the failure rather than an empty board, and a throw inside a store
 * notification would take the page down with it.
 */
export function boardFrom(data: BoardWire): BoardWire | null {
  // **A record missing its list cannot be drawn as an empty one**: an absent
  // list is a shape this build cannot read, and the page says so.
  if (!Array.isArray(data.projects)) return null;
  // **An entry that is not a record is the same failure**, not a throw: a
  // narrowing that threw would leave the page drawing the board it had,
  // with nothing said (rule 22). An array is no record here (`typeof []` is
  // `object`), and an entry without a `project` object has no identity for
  // the page to place - drawing either would throw at the first `project.org`.
  const entries: unknown[] = data.projects;
  if (entries.some((row) => !isRecord(row) || !isRecord((row as { project?: unknown }).project))) {
    return null;
  }
  return stable(data, () => ({
    projects: stable(data.projects, () => data.projects.map(projectBoardRow)),
  }));
}

/** One project as the board draws it, narrowed once and reused while it is
 *  the same record. */
function projectBoardRow(row: ProjectBoardWire): ProjectBoardWire {
  return stable(row, () => ({
    ...row,
    rows: (row.rows ?? []).map(rowFrom),
    detail: (row.detail ?? []).map(rowFrom),
    crons: row.crons ?? [],
    attention: row.attention ?? null,
  }));
}

/**
 * Whether a board subscriber hears this update - the server's own
 * `Subject::Board::covers`, and the one place it lives on this side.
 *
 * The three variants that move what the board's snapshot carries - a task
 * write, a schedule set and a connector set - and the six seat events a row's
 * `stale` mark is read from (a seat starting, connecting, being replaced,
 * releasing, failing to connect, or a thread's status moving). A row's ages
 * move with the clock instead, which the page's own beat answers. The home
 * hears the task write too, because its fleet counts are derived from the
 * same tasks; it hears neither of the other sets, because its payload no
 * longer carries them. A row's ages and marks move with the page's clock
 * instead (`board/clock.ts`), so no frame is due for them.
 */
export const BOARD_VARIANTS: readonly string[] = [
  'tasks_changed',
  // One row read whole, answering a drawer's own ask.
  'task_detail',
  'cron_schedules_changed',
  'connector_subscriptions_changed',
  // A row's owner-gone chip is read from seat liveness.
  'spawning',
  'connected',
  'session_replaced',
  'releasing',
  'connection_failed',
  'thread_status_changed',
];

export function coversBoard(update: SessionUpdate): boolean {
  if (typeof update === 'string') return false;
  const [variant] = Object.keys(update);
  return variant !== undefined && BOARD_VARIANTS.includes(variant);
}

/** One frame's project key, as the board places it: org and project name. */
function projectOf(key: unknown): { org: string; name: string } | null {
  if (typeof key !== 'object' || key === null) return null;
  const org = (key as { org?: unknown }).org;
  const name = (key as { project?: unknown }).project;
  if (typeof org !== 'string' || typeof name !== 'string') return null;
  return { org, name };
}

/**
 * The project's task set a `tasks_changed` frame carries, or `null`.
 *
 * **The frame carries the whole set**, so a task write is applied to the drawn
 * rows rather than answered with a whole board read (rule 32; the read was
 * 3 MB and ran at 0.39/s while a seat was on screen - #3063).
 */
export function tasksFrame(
  update: SessionUpdate,
): { project: { org: string; name: string }; tasks: unknown[] } | null {
  if (typeof update === 'string') return null;
  const payload = (update as { tasks_changed?: { key?: unknown; tasks?: unknown } }).tasks_changed;
  if (payload === undefined || !Array.isArray(payload.tasks)) return null;
  const project = projectOf(payload.key);
  if (project === null) return null;
  return { project, tasks: payload.tasks };
}

/** The project's schedule set a `cron_schedules_changed` frame carries, or `null`. */
export function cronsFrame(
  update: SessionUpdate,
): { project: { org: string; name: string }; crons: unknown[] } | null {
  if (typeof update === 'string') return null;
  const payload = (update as { cron_schedules_changed?: { key?: unknown; crons?: unknown } })
    .cron_schedules_changed;
  if (payload === undefined || !Array.isArray(payload.crons)) return null;
  const project = projectOf(payload.key);
  if (project === null) return null;
  return { project, crons: payload.crons };
}

/**
 * The project's connector sets a `connector_subscriptions_changed` frame
 * carries, or `null`.
 *
 * **The frame carries both sets whole**, exactly as the snapshot's
 * `ProjectConnectorsWire` holds them, so a board that already holds the
 * project draws them from the frame. A frame missing either set is one this
 * build cannot read: the caller keeps its read, because the failure direction
 * is a read rather than a wrong value on screen.
 */
export function connectorsFrame(
  update: SessionUpdate,
): { project: { org: string; name: string }; gotify: unknown[]; slack: unknown[] } | null {
  if (typeof update === 'string') return null;
  const payload = (
    update as {
      connector_subscriptions_changed?: { key?: unknown; gotify?: unknown; slack?: unknown };
    }
  ).connector_subscriptions_changed;
  if (payload === undefined) return null;
  if (!Array.isArray(payload.gotify) || !Array.isArray(payload.slack)) return null;
  const project = projectOf(payload.key);
  if (project === null) return null;
  return { project, gotify: payload.gotify, slack: payload.slack };
}

/**
 * Apply one project's task set to the drawn board, without a read.
 *
 * **The task facts come from the frame; the board's derived facts stay what
 * the last read said.** `worked_secs`, the marks, the rollup, the parent's
 * subject, the blocks and the transition history are the server's own
 * computation and no frame carries them - so a row that was drawn keeps them,
 * and a row that is new draws with their empty values and a `read_at` of the frame that
 * introduced it (`board/clock.ts`), so its worked time starts there rather
 * than at the last whole read. A row the frame does not name is DROPPED from
 * the drawn rows: the frame is the project's whole live set, so an omission
 * is a terminal move, and the next whole read is not asked to guess it back.
 *
 * Returns `null` when the board holds no snapshot to apply into (the first
 * read is still owed), which is the one case the caller still reads.
 */
export function applyTasks(
  wire: BoardWire | null,
  project: { org: string; name: string },
  tasks: readonly unknown[],
  readAt: number,
): BoardWire | null {
  if (wire === null) return null;
  const at = wire.projects.findIndex(
    (held) => held.project.org === project.org && held.project.name === project.name,
  );
  // A project the drawn board does not hold has nowhere to apply into: the
  // caller still owes a read (#3074 review).
  if (at === -1) return null;
  const held = wire.projects[at];
  if (held === undefined) return null;
  const byId = new Map(held.rows.map((row) => [row.task.id, row] as const));
  const detail = new Map((held.detail ?? []).map((entry) => [entry.task.id, entry] as const));
  const order: string[] = [];
  for (const entry of tasks) {
    const fresh = rowFrom({ task: entry });
    const prior = byId.get(fresh.task.id);
    const heldWhole = detail.get(fresh.task.id);
    // **The frame carries the full task, the lanes carry window rows.** A row
    // the page holds whole - a lane row with a brief or a move, or a copy in
    // the drawer set - takes the frame's fresh brief (a cleared one, null,
    // included) and the drawer copy's task is refreshed too, so a later read
    // cannot resurrect the old words. A history-less window row stays
    // brief-free: painting a brief onto it would make it look like a whole
    // copy the drawer holds.
    const whole =
      heldWhole !== undefined ||
      (prior !== undefined && (prior.task.detail !== null || prior.history_total > 0));
    const task = whole ? fresh.task : { ...fresh.task, detail: null };
    if (heldWhole !== undefined) {
      detail.set(fresh.task.id, {
        ...heldWhole,
        task: { ...heldWhole.task, ...fresh.task },
      });
    }
    byId.set(
      fresh.task.id,
      prior === undefined
        ? // **A row the frame introduces is anchored to this frame**: its
          // worked figure is empty as of now, not as of the last whole read.
          { ...fresh, task, read_at: readAt }
        : {
            ...prior,
            task,
            // **A row this frame starts running is anchored here.** Its
            // worked figure has not been accruing at the read, so counting
            // from the read would credit it with time it never ran.
            ...(prior.task.status !== 'in_progress' && fresh.task.status === 'in_progress'
              ? { read_at: readAt }
              : {}),
          },
    );
    order.push(fresh.task.id);
  }
  // **The frame is the whole live set**, so a row it does not name is gone:
  // the drawn order stays for the rows it does name (the core's own
  // `tasks_for_project` and the board's rows are the same population), and a
  // row the frame introduces is appended.
  const named = new Set(order);
  // **A row the frame omits that was in the lanes has left the live set** (a
  // terminal move): a drawer copy of it is stale, so it goes and an open
  // drawer re-asks for the closed row. A closed row already held in `detail`
  // only is not in the lanes and stays.
  const gone = new Set(held.rows.map((row) => row.task.id).filter((id) => !named.has(id)));
  const rows: BoardRow[] = [];
  for (const row of held.rows) {
    if (named.has(row.task.id)) {
      const next = byId.get(row.task.id);
      if (next !== undefined) rows.push(next);
    }
  }
  for (const id of order) {
    if (!held.rows.some((row) => row.task.id === id)) {
      const added = byId.get(id);
      if (added !== undefined) rows.push(added);
    }
  }
  const projects = [...wire.projects];
  projects[at] = {
    ...held,
    rows,
    detail: [...detail.values()].filter((entry) => !gone.has(entry.task.id)),
  };
  return { projects };
}

/**
 * The one row a `task_detail` frame carries, or `null`.
 *
 * The frame answers a drawer's ask: the record with its brief and its
 * history, which the board's bulk read leaves out. `row` is null when the id
 * named nothing live or archived - a row can close between a read and the
 * ask.
 */
export function taskDetailFrame(
  update: SessionUpdate,
): { project: { org: string; name: string }; row: unknown } | null {
  if (typeof update === 'string') return null;
  const payload = (
    update as {
      task_detail?: { key?: unknown; project?: unknown; row?: unknown };
    }
  ).task_detail;
  if (payload === undefined) return null;
  const project = projectOf(payload.key);
  if (project === null || typeof payload.project !== 'string') return null;
  return { project, row: payload.row ?? null };
}

/**
 * Apply one full row into the drawn board, replacing the row the bulk read
 * carried for its id. A live row the drawn board does not hold is appended to
 * the lanes; **a closed row lands in the project's `detail` set**, where the
 * drawer that asked reads it - the lanes draw live work only, and the
 * archived shelf's door is a closed row's way into its own page.
 */
export function applyDetail(
  wire: BoardWire | null,
  project: { org: string; name: string },
  row: unknown,
): BoardWire | null {
  if (wire === null || row === null || row === undefined) return null;
  const at = wire.projects.findIndex(
    (held) => held.project.org === project.org && held.project.name === project.name,
  );
  if (at === -1) return null;
  const held = wire.projects[at];
  if (held === undefined) return null;
  const full = rowFrom(row);
  const known = held.rows.some((entry) => entry.task.id === full.task.id);
  const ended =
    full.task.status === 'completed' ||
    full.task.status === 'failed' ||
    full.task.status === 'canceled';
  const rows = held.rows.map((entry) => (entry.task.id === full.task.id ? full : entry));
  if (!known && !ended) rows.push(full);
  const detail = [...(held.detail ?? [])];
  const heldDetail = detail.findIndex((entry) => entry.task.id === full.task.id);
  if (heldDetail !== -1) {
    detail[heldDetail] = full;
  } else if (!known) {
    detail.push(full);
  }
  const projects = [...wire.projects];
  projects[at] = { ...held, rows, detail };
  return { projects };
}

/**
 * Carry the drawer's own rows across a whole board read.
 *
 * **`detail` is page-held, not read data.** A read replaces the wire, and a
 * drawer open on a closed row - or on a live row that has since ended -
 * would lose the only copy the read never carries. Each project's detail
 * rows survive by id; one whose live copy the new read now carries is
 * dropped, because the lanes' copy is the fresher one.
 */
export function carryDetail(previous: BoardWire | null, next: BoardWire): BoardWire {
  if (previous === null) return next;
  const projects = next.projects.map((held) => {
    const before = previous.projects.find(
      (entry) => entry.project.org === held.project.org && entry.project.name === held.project.name,
    );
    if (before === undefined) return held;
    const fresh = new Map(held.rows.map((row) => [row.task.id, row]));
    // **A whole copy the page already holds survives a bulk read.** The
    // read carries the window's fields only - no brief, no history - so the
    // drawer's row would lose both on the next whole read. The drawer's own
    // set always stands unless the read carries a whole copy of the same
    // row; a copy from the lanes is carried only when it is itself whole.
    const detail = [...(held.detail ?? [])];
    const carry = (row: BoardRow): void => {
      const now = fresh.get(row.task.id);
      if (now !== undefined && (now.task.detail !== null || now.history_total > 0)) return;
      const at = detail.findIndex((entry) => entry.task.id === row.task.id);
      if (at === -1) {
        detail.push(row);
      } else {
        // **A copy with history outranks one without**: the page's detail
        // copy is carried before the lanes', and a history-bearing whole copy
        // must not be replaced by a history-less one for the same row.
        const was = detail[at];
        if (was === undefined || row.history_total >= was.history_total) detail[at] = row;
      }
    };
    for (const row of before.detail ?? []) carry(row);
    for (const row of before.rows) {
      // **A lane row carrying a brief or a move is a whole copy**: a
      // `tasks_changed` frame no longer paints `detail` onto a history-less
      // window row, so a pre-history row with a brief is real and carries.
      if (row.task.detail !== null || row.history_total > 0) carry(row);
    }
    return { ...held, detail };
  });
  return { projects };
}

/** Apply one project's schedule set to the drawn board, without a read. */
export function applyCrons(
  wire: BoardWire | null,
  project: { org: string; name: string },
  crons: readonly unknown[],
): BoardWire | null {
  if (wire === null) return null;
  const at = wire.projects.findIndex(
    (held) => held.project.org === project.org && held.project.name === project.name,
  );
  if (at === -1) return null;
  const held = wire.projects[at];
  if (held === undefined) return null;
  const projects = [...wire.projects];
  projects[at] = { ...held, crons: crons as CronEntry[] };
  return { projects };
}

/**
 * Apply one project's connector sets to the drawn board, without a read.
 *
 * **Both sets come from the frame whole**, and only into a project the drawn
 * board holds: a project it does not hold has nowhere to apply into, so the
 * caller keeps its read. The sets are left `unknown` here and narrowed by
 * `rowConnectors` at the draw, exactly as the snapshot's own copy is.
 */
export function applyConnectors(
  wire: BoardWire | null,
  project: { org: string; name: string },
  gotify: readonly unknown[],
  slack: readonly unknown[],
): BoardWire | null {
  if (wire === null) return null;
  const at = wire.projects.findIndex(
    (held) => held.project.org === project.org && held.project.name === project.name,
  );
  if (at === -1) return null;
  const held = wire.projects[at];
  if (held === undefined) return null;
  const projects = [...wire.projects];
  projects[at] = { ...held, connectors: { gotify, slack } };
  return { projects };
}
