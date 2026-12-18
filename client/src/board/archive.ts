/**
 * The board's closed view over a live connection: the archive's one read.
 *
 * **One read per opening of the toggle, not a subscription.** The archived
 * set is history - a page that keeps it open re-reads only when the toggle
 * is pressed again or the page recovers, and the board's own store already
 * hears the task writes that moved a row onto this shelf. Carrying the set
 * on a stream would hold a growing history on the page for the whole visit.
 */

import type { Connection } from '../socket';
import { rowFrom, type Task } from '../wire/home';

/** One project's closed rows: the terminal live rows, then the archive. */
export interface ProjectArchivedWire {
  project: { org: string; name: string };
  rows: Task[];
}

export interface ArchivedWire {
  projects: ProjectArchivedWire[];
  /** The store could not be read: the toggle says so rather than an empty shelf. */
  refused?: string | null;
}

/** What the toggle draws: the read, the refusal, or the wait for one. */
export interface ArchivedRead {
  wire: ArchivedWire | null;
  refused: string | null;
}

/** A closed row as the board reads a task: the same narrowing as a row's. */
export function closedTaskFrom(entry: unknown): Task {
  return rowFrom({ task: entry }).task;
}

/** The closed view's snapshot, narrowed where it enters. */
export function archivedFrom(data: unknown): ArchivedWire {
  const held = (typeof data === 'object' && data !== null ? data : {}) as {
    projects?: unknown;
    refused?: unknown;
  };
  const projects = Array.isArray(held.projects) ? held.projects : [];
  const read: ProjectArchivedWire[] = [];
  let malformed = false;
  for (const entry of projects) {
    const project = (entry as { project?: { org?: unknown; name?: unknown } } | null)?.project;
    const rows = (entry as { rows?: unknown }).rows;
    if (typeof project?.org !== 'string' || typeof project.name !== 'string') {
      // **A project entry this client cannot read is a failure, not a shorter
      // shelf.** Dropping it would draw the archive as though that project had
      // nothing closed, and the reader would believe it (rule 25).
      malformed = true;
      continue;
    }
    read.push({
      project: { org: project.org, name: project.name },
      rows: (Array.isArray(rows) ? rows : []).map(closedTaskFrom),
    });
  }
  return {
    refused:
      typeof held.refused === 'string'
        ? held.refused
        : malformed
          ? 'the archive carried a project this client could not read'
          : null,
    projects: read,
  };
}

/**
 * Ask for the closed view once: resolve on the first snapshot or refusal, or
 * when the connection reports closed. No timer gives up on it; the toggle's
 * own reopen asks again.
 */
export function readArchived(connection: Connection): Promise<ArchivedRead> {
  return new Promise((resolve) => {
    let settled = false;
    let stopStore: (() => void) | null = null;
    let stopStatus: () => void = () => {};
    const finish = (value: ArchivedRead): void => {
      if (settled) return;
      settled = true;
      stopStore?.();
      stopStatus();
      stopStore = null;
      stopStatus = () => {};
      connection.unsubscribe('archived');
      resolve(value);
    };
    // **The status listener goes on before the subscribe.** A closed
    // connection answers subscribe with a refused store whose value fires
    // synchronously; registering the listener after that never stops it.
    stopStatus = connection.onStatus((status) => {
      if (status === 'closed') {
        finish({ wire: null, refused: 'the connection closed before the archive answered' });
      }
    });
    if (settled) return;
    const store = connection.subscribe('archived');
    const stop = store.value.subscribe((held) => {
      if (held.state.kind === 'ready') {
        // A read can be answered and still carry a store failure: the shelf
        // draws the refusal, never an empty list that reads as "nothing has
        // ended".
        const wire = archivedFrom(held.snapshot);
        finish(
          wire.refused === null || wire.refused === undefined
            ? { wire, refused: null }
            : { wire: null, refused: wire.refused },
        );
      } else if (held.state.kind === 'refused') {
        finish({ wire: null, refused: held.state.why });
      }
    });
    // A synchronous answer ran `finish` before `stop` existed; release the
    // subscription now rather than leaving it live.
    if (settled) stop();
    else stopStore = stop;
  });
}
