/**
 * The board over a live connection: the whole record its subscribe answer
 * carries, and every patch the socket applies into it after that.
 *
 * **One store per (connection, project), shared by the pages that draw it.**
 * The board page and the session rail both read the project's board, and a
 * second subscription would make the server encode the same rows twice. The
 * subscription opens with the first reader and goes with the last, so a home
 * page that draws no board pays nothing for it - and two projects hold two
 * stores, each on its own subject.
 *
 * **The page has no beat.** What the server computes at read time and the
 * clock moves - worked time, ages, the overdue/no-movement/waiting marks - is
 * re-derived at draw time from the row's own timestamps (`board/clock.ts`),
 * so a watched board advances without a read and nothing is sent for a
 * subject that did not change.
 */

import { writable, type Readable, type Writable } from 'svelte/store';

import { subjectKey, type Subject } from '../protocol';
import type { Connection, ConnectionStatus } from '../socket';
import type { Store } from '../stores';
import {
  applyConnectors,
  applyCrons,
  applyDetail,
  applyTasks,
  boardFrom,
  carryDetail,
  connectorsFrame,
  coversBoard,
  cronsFrame,
  taskDetailFrame,
  tasksFrame,
  type BoardRead,
  type BoardWire,
  type ProjectBoardWire,
} from '../wire/board';
import { patchCount, sameValue } from '../wire/equal';
import { tasksChanged, type BoardRow } from '../wire/home';

const NOTHING: BoardRead = { wire: null, refused: null };

/** Two values with the same fields and the same values, by identity. */
function sameFields(before: object, next: object): boolean {
  const left = before as Record<string, unknown>;
  const right = next as Record<string, unknown>;
  const keys = Object.keys(left);
  if (keys.length !== Object.keys(right).length) return false;
  return keys.every((key) => left[key] === right[key]);
}

/** The previous list when it is the same elements in the same order. */
function reuseList<T>(before: readonly T[] | undefined, next: T[]): T[] {
  if (before === undefined || before.length !== next.length) return next;
  for (let at = 0; at < next.length; at += 1) {
    if (before[at] !== next[at]) return next;
  }
  return before as T[];
}

/** One project of the drawn record, by its org and name. */
function drawnProject(
  previous: BoardWire | null,
  project: ProjectBoardWire,
): ProjectBoardWire | null {
  if (previous === null) return null;
  return (
    previous.projects.find(
      (held) =>
        held.project.org === project.project.org && held.project.name === project.project.name,
    ) ?? null
  );
}

/**
 * Give back the project objects nothing moved.
 *
 * **The narrowing keeps every row a patch did not carry** (`wire/stable.ts`),
 * so a project's record is unchanged when its rows and its own lists are -
 * and a record a page already holds must stay the record it holds, or every
 * project's task rows re-derive for one project's write.
 */
function reuseProjects(previous: BoardWire | null, next: BoardWire): BoardWire {
  if (previous === null) return next;
  const projects = next.projects.map((project) => {
    const before = drawnProject(previous, project);
    if (before === null) return project;
    const rows = reuseList(before.rows, project.rows);
    const detail = reuseList(before.detail, project.detail ?? []);
    const merged =
      rows === project.rows && detail === project.detail ? project : { ...project, rows, detail };
    return sameFields(before, merged) ? before : merged;
  });
  const unchanged =
    projects.length === previous.projects.length &&
    projects.every((project, at) => project === previous.projects[at]);
  return unchanged ? previous : { projects };
}

const STORES = new WeakMap<Connection, Map<string, Readable<BoardRead>>>();

/**
 * Watch one project's board, sharing one store with every other reader of
 * that project on this connection.
 *
 * **The key is the subject's**, so two projects hold two stores and each
 * subscribes only its own `{ board: { org, name } }`. A connection that
 * closed keeps its stores in this map; a store re-subscribes when a reader
 * takes it again, exactly as a store with no readers does.
 */
export function watchBoard(
  connection: Connection,
  project: { org: string; name: string },
): Readable<BoardRead> {
  let held = STORES.get(connection);
  if (held === undefined) {
    held = new Map<string, Readable<BoardRead>>();
    STORES.set(connection, held);
  }
  const key = subjectKey({ board: project });
  const existing = held.get(key);
  if (existing !== undefined) return existing;
  const view = boardStore(connection, project);
  held.set(key, view);
  return view;
}

function boardStore(
  connection: Connection,
  project: { org: string; name: string },
): Readable<BoardRead> {
  const subject: Subject = { board: project };
  let held: Store | null = null;
  /** The tasks each project last announced, so an unchanged set is no redraw. */
  const lastTasks = new Map<string, string>();
  /** The last board draw, so a frame's own facts can be applied into it. */
  let drawn: BoardWire | null = null;
  /** The value last published, so a draw that says nothing new notifies no
   *  reader and invalidates no derived state. */
  let published: BoardRead | null = null;
  /**
   * What the last draw was made from, so the store's own notifications -
   * which fire for a pushed frame as much as for a new record - redraw only
   * when the record or the store's state actually moved.
   */
  let seenSnapshot: unknown = null;
  let seenVersion: number | null = null;
  let seenState: string | null = null;
  let seenHeld = 0;
  let stopStore: (() => void) | null = null;
  let stopMessages: (() => void) | null = null;
  let stopStatus: (() => void) | null = null;
  /** The instant the drawn record was received; the clock's own base. */
  let readAt = 0;
  /** The record those values were last taken from. */
  let drawnSnapshot: unknown = null;
  let drawnVersion: number | null = null;
  /**
   * When each row's clock readings were captured, by task id.
   *
   * **A row is anchored to the write that carried it**, not to the newest
   * write of any row: a patch carries only the rows that moved, and
   * re-anchoring every row to it would draw an untouched row's age short by
   * the time since the last whole read. A whole read carries every row and
   * so re-anchors all of them.
   */
  const anchors = new Map<string, number>();
  /** The raw rows the last write left, so identity says which rows it carried. */
  const carried = new Map<string, unknown>();
  /**
   * The row each project's clock anchor was stamped on.
   *
   * **A row that did not move is the same row the page already draws**: the
   * narrowed object is reused while its record is (`wire/stable.ts`), so the
   * stamp only has to be applied again when the record or its anchor moved.
   * Re-copying every row on every patch was the whole board rebuilt for the
   * one project the patch carried.
   */
  const anchored = new Map<string, { source: BoardRow; at: number; row: BoardRow }>();

  /**
   * Anchor the rows this write carried to the instant it landed.
   *
   * **Identity is what says which rows moved.** The patch application copies
   * the list and replaces only the entries a `set` names (`wire/patch.ts`),
   * so an untouched row is the same object it was after the last write; a
   * whole read parses a new record and every row in it is new. A row the
   * write brought is anchored here, and one it did not keeps the anchor it
   * got when it last arrived - which is what lets the server send only the
   * rows that moved without the untouched rows' ages collapsing toward the
   * last read.
   */
  function anchorRows(data: unknown, at: number): void {
    const projects = (data as { projects?: unknown } | null)?.projects;
    if (!Array.isArray(projects)) return;
    const seen = new Set<string>();
    for (const project of projects) {
      const rows = (project as { rows?: unknown } | null)?.rows;
      if (!Array.isArray(rows)) continue;
      for (const row of rows) {
        const id = (row as { task?: { id?: unknown } } | null)?.task?.id;
        if (typeof id !== 'string') continue;
        seen.add(id);
        // **A row is anchored to the write that MOVED it.** A patch whose
        // entry is the record the page already holds did not move it, and
        // moving its anchor would shave the elapsed time off its drawn age.
        const before = carried.get(id);
        if (before === undefined || !sameValue(before, row)) anchors.set(id, at);
        carried.set(id, row);
      }
    }
    for (const id of [...anchors.keys()]) {
      if (!seen.has(id)) {
        anchors.delete(id);
        carried.delete(id);
        anchored.delete(id);
      }
    }
  }

  /** One row with its own clock anchor stamped on it, reused while it holds.
   *  `landed` is the record's own instant, the fallback for a row that has
   *  carried no anchor yet. */
  function anchoredRow(row: BoardRow, landed: number): BoardRow {
    const at = anchors.get(row.task.id) ?? landed;
    const held = anchored.get(row.task.id);
    // **The same record under a fresh object is the same row**: a patch that
    // re-sends an unchanged entry draws the row the page already holds.
    if (
      held !== undefined &&
      held.at === at &&
      (held.source === row || sameValue(held.source, row))
    ) {
      anchored.set(row.task.id, { source: row, at, row: held.row });
      return held.row;
    }
    const next = { ...row, read_at: at };
    anchored.set(row.task.id, { source: row, at, row: next });
    return next;
  }

  /** The narrowed record with each row's own clock anchor stamped on it. */
  function anchorRecord(record: BoardWire, previous: BoardWire | null, landed: number): BoardWire {
    return {
      projects: record.projects.map((project) => {
        const rows = project.rows.map((row) => anchoredRow(row, landed));
        const before = drawnProject(previous, project);
        return { ...project, rows: reuseList(before?.rows, rows) };
      }),
    };
  }

  /**
   * Draw the store's record.
   *
   * **The store is the page's whole source**: the socket applies every patch
   * to it in place, so this reads whatever the record is now, with no ask and
   * nothing to race.
   */
  function read(): void {
    if (held === null) return;
    const state = held.state();
    if (state.kind === 'refused') {
      // Nothing to apply into: a frame that landed before the refusal must
      // not paint the refused subject back (#3074 review).
      drawn = null;
      publish({
        wire: null,
        refused: state.why,
        readAt,
        resyncing: false,
        heldPatches: held.unexpected(),
      });
      return;
    }
    const data = held.snapshot();
    const version = held.version();
    // **The clock is the record's, not the store state's.** A version gap
    // moves the state without a new record, and stamping the receive time
    // there would undercount a running row's worked time by the gap.
    let landed = readAt;
    if (data !== drawnSnapshot || version !== drawnVersion) {
      drawnSnapshot = data;
      drawnVersion = version;
      landed = Date.now();
      anchorRows(data, landed);
    }
    const record = data === null ? null : boardFrom(data as unknown as BoardWire);
    // **A whole read never carries the drawer's own rows; they survive it.**
    // The record replaces the lanes, and a row the drawer asked whole keeps
    // its brief and history across the read. **Then the projects nothing
    // moved get their identity back**: a patch carries one project's rows,
    // and the board the page already draws for the others is still theirs.
    const previous = drawn;
    const carried =
      record === null ? null : carryDetail(previous, anchorRecord(record, previous, landed));
    let next = carried === null ? null : reuseProjects(previous, carried);
    // **A record that draws the same board is no news.** The read's objects
    // are fresh, but every drawn fact is the one already on screen, and
    // re-stamping the clock would move the page's figures for a record that
    // did not move. The drawn wire keeps its own read instant.
    if (previous !== null && next !== null && sameValue(previous, next)) {
      next = previous;
    } else {
      readAt = landed;
    }
    drawn = next;
    publish({
      wire: drawn,
      refused: null,
      // **A malformed record is a failure, not an empty board**: `null` from
      // the narrowing is this client's own state, and the page draws it.
      failed: data !== null && record === null ? 'the board record could not be read' : null,
      readAt,
      resyncing: state.kind === 'resyncing',
      heldPatches: held.unexpected(),
    });
  }

  /**
   * Hand the drawn board to its readers, unless it says what the last draw
   * said.
   *
   * **A fold and a read both write the view whole**, so this is the one door:
   * a draw whose wire, refusal, clock and held patches are the ones already
   * published notifies nobody and invalidates no derived value.
   */
  function publish(next: BoardRead): void {
    if (
      published !== null &&
      published.wire === next.wire &&
      published.refused === next.refused &&
      published.failed === next.failed &&
      published.readAt === next.readAt &&
      published.resyncing === next.resyncing &&
      patchCount(published.heldPatches) === patchCount(next.heldPatches)
    ) {
      return;
    }
    published = next;
    view.set(next);
  }

  /**
   * The view a frame's fold is written with.
   *
   * **A frame carries one project's facts and the board's clock stays where
   * the last whole read put it.** The derived figures a fold leaves in place
   * were computed at that read, so re-stamping the clock here would
   * re-anchor every other project's worked time to this frame. The held
   * patches and the catching-up state ride every write for the same reason
   * the wire does: `view.set` replaces the value whole, and a fold that names
   * only the wire drops both from the page.
   */
  function folded(): BoardRead {
    return {
      wire: drawn,
      refused: null,
      failed: null,
      readAt,
      resyncing: held?.state().kind === 'resyncing',
      heldPatches: held?.unexpected() ?? [],
    };
  }

  function watch(): void {
    held = connection.subscribe(subject);
    stopStore = held.value.subscribe(() => {
      if (held === null) return;
      const snapshot = held.snapshot();
      const version = held.version();
      const state = held.state().kind;
      // **A held patch redraws too**: the list is how the page says a frame
      // it could not place was kept rather than dropped (rule 25).
      const heldPatches = held.unexpected().length;
      if (
        snapshot === seenSnapshot &&
        version === seenVersion &&
        state === seenState &&
        heldPatches === seenHeld
      ) {
        return;
      }
      seenSnapshot = snapshot;
      seenVersion = version;
      seenState = state;
      seenHeld = heldPatches;
      read();
    });
    stopMessages = connection.onMessage((message) => {
      if (message.kind !== 'update' || !coversBoard(message.update)) return;
      // **A refused subject draws its refusal, and the news is not lost**:
      // nothing may paint over the refusal, while the whole read that
      // re-establishes the subject spends what arrived here (#3074 review).
      if (held?.state().kind === 'refused') return;
      const tasks = tasksChanged(message.update);
      if (tasks !== null) {
        // An unchanged set is no news: the chase used to re-announce every
        // project every 30 s.
        if (lastTasks.get(tasks.project) === tasks.digest) return;
        lastTasks.set(tasks.project, tasks.digest);
        // **The frame carries the project's whole set**, so a task write is
        // applied into the drawn board at once; the patch that follows it
        // carries the server's own derivation (#3063, rule 32).
        const frame = tasksFrame(message.update);
        const applied =
          frame === null ? null : applyTasks(drawn, frame.project, frame.tasks, Date.now());
        if (applied !== null) {
          drawn = applied;
          publish(folded());
        }
        return;
      }
      // **A drawer's own ask, applied where it lands.** The frame carries one
      // row whole - its brief and its history - so the drawer opens from the
      // frame rather than a whole board read.
      const detail = taskDetailFrame(message.update);
      if (detail !== null) {
        const applied = applyDetail(drawn, detail.project, detail.row ?? null);
        if (applied !== null) {
          drawn = applied;
          publish(folded());
        }
        return;
      }
      const crons = cronsFrame(message.update);
      if (crons !== null) {
        const applied = applyCrons(drawn, crons.project, crons.crons);
        if (applied !== null) {
          drawn = applied;
          publish(folded());
        }
        return;
      }
      if (Object.keys(message.update).includes('connector_subscriptions_changed')) {
        // **The frame carries both sets whole**, so a project the drawn board
        // holds draws them without a read.
        const connectors = connectorsFrame(message.update);
        const applied =
          connectors === null
            ? null
            : applyConnectors(drawn, connectors.project, connectors.gotify, connectors.slack);
        if (applied !== null) {
          drawn = applied;
          publish(folded());
        }
      }
      // **A frame this page cannot fold is not lost**: it marked the board
      // dirty on the server, and the patch that answers it redraws the store
      // within the coalescing window. There is no read to ask for.
    });
    // A drop leaves the store's record in place - the page keeps drawing what
    // it last read while the reconnect re-subscribes; the answer re-seeds the
    // store and the subscription above redraws it.
    stopStatus = connection.onStatus((next: ConnectionStatus) => {
      if (next !== 'open') drawn = null;
    });
  }

  function unwatch(): void {
    stopMessages?.();
    stopStatus?.();
    stopStore?.();
    stopMessages = null;
    stopStatus = null;
    stopStore = null;
    connection.unsubscribe(subject);
    held = null;
    drawn = null;
  }

  const view: Writable<BoardRead> = writable(NOTHING, () => {
    watch();
    read();
    return unwatch;
  });

  return { subscribe: view.subscribe };
}
