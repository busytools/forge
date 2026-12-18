/**
 * One subject's stream, applied against the version its store holds.
 *
 * **One rule for every client, not a copy per client.** The page holds the
 * socket on every client; the frames arrive through one connection, and a
 * version rule kept in more than one place is a version rule that drifts. So
 * the connection brings only what is its own - the stores it holds, how a
 * whole read is asked for, and where a report goes - and the placing rule
 * lives here once.
 *
 * The rules it owns are the ones the wire contract states:
 *
 * - a snapshot is the whole read: it seeds the store and the version the next
 *   patch is placed against, and it ends whatever gap the subject waited on;
 * - a patch that lands before that first answer is held with the store, and
 *   the answer already in flight seeds it: the read is at least as new as
 *   the patch, so asking again here bought a second whole encode of a subject
 *   already being read (the duplicate-board-read row f6ec21b7's 2026-12-10
 *   06:21:39Z pair, 11:51:39 IST);
 * - a patch applies only as the next number, and anything else - a skipped
 *   number, a record patch with no number, a patch this client cannot read -
 *   is a gap: the store keeps its record, the patch is held as unexpected so
 *   a page draws it as itself (rule 25), and one whole read is asked for;
 * - a second gap while that read is in flight rides the same ask, so a stream
 *   of frames can never become a poll.
 */

import type { Ask } from '../perf';
import { seatOfSubject, subjectKey, type Subject } from '../protocol';
import type { Store } from '../stores';
import { applyPatchFor } from './patch';

/** What a transport tells this module about its own connection. */
export interface StreamHost {
  /** The store a subject is held under, or `undefined` when none was read. */
  store(subject: Subject): Store | undefined;
  /**
   * Ask for one whole read of the subject.
   *
   * `false` when the connection cannot carry the ask - a dropped socket reads
   * nothing, because its reconnect re-subscribes every held subject and that
   * answer is the read the gap wanted.
   */
  refresh(subject: Subject, options?: { ask?: Ask }): boolean;
  /** Say what could not be placed, with the payload, rather than dropping it. */
  report(why: string, data?: unknown): void;
}

/** The stream state one connection keeps for its subjects. */
export class SubjectStreams {
  /**
   * Subjects waiting on the one whole read a version gap earns.
   *
   * **One read per gap, never a loop.** A second gap while that read is in
   * flight is the same fault and rides the same ask; only a snapshot (or the
   * subject ending) clears the entry, so the next real gap asks again.
   */
  private readonly resyncing = new Set<string>();

  constructor(private readonly host: StreamHost) {}

  /** A whole read: the store takes it, and any gap it waited on ends. */
  snapshot(subject: Subject, version: unknown, data: unknown): void {
    this.resyncing.delete(subjectKey(subject));
    this.host.store(subject)?.set(data, typeof version === 'number' ? version : undefined);
  }

  /** One patch, placed against the version its store holds. */
  patch(subject: Subject, version: unknown, data: unknown): void {
    const store = this.host.store(subject);
    const key = subjectKey(subject);
    if (store === undefined) {
      // **A patch for a subject this connection never read is a bug on one
      // side or the other.** There is no store to draw it in, so it is
      // reported with its payload rather than vanishing.
      this.host.report(`a patch arrived for ${key}, which this connection never read`, data);
      return;
    }
    const arrived = typeof version === 'number' ? version : null;
    // A seat's patch is unversioned; a record's - the home's, a project's
    // board's - carries its number, so the board is not read as a seat here.
    const seat = seatOfSubject(subject) !== null;
    // **A patch before the first answer is not a lost read.** A loading
    // store's read is already on its way (or the connection's reconnect
    // re-subscribes the subject and that answer seeds it), and its answer is
    // at least as new as this patch - the
    // server takes the read after the update that emitted it, and a change
    // the read could not carry arrives as its own patch against the answered
    // base. So the patch is held with the store (rule 25) and the answer
    // seeds it; asking for a whole read here bought a second encode of a
    // subject already being read (the duplicate-board-read row f6ec21b7's
    // 2026-12-10 06:21:39Z pair, 11:51:39 IST). A seat is covered too: its
    // patches carry no version, and its first answer - the server's record
    // or pushed snapshot - is at least as new as any patch that landed before
    // it.
    if (store.state().kind === 'loading') {
      store.unplaced(data);
      return;
    }
    const held = store.version();
    if (arrived === null && !seat) {
      // A record subject's patch has no place without its number.
      this.gap(subject, store, 'an unversioned patch');
      store.unplaced(data);
      return;
    }
    if (arrived !== null && (held === null || arrived !== held + 1)) {
      this.gap(
        subject,
        store,
        held === null ? `version ${arrived} before any read` : `version ${arrived} over ${held}`,
      );
      store.unplaced(data);
      return;
    }
    const applied = applyPatchFor(subject, store.snapshot(), data);
    if (applied === null) {
      this.gap(subject, store, 'a patch this client could not read');
      store.unplaced(data);
      return;
    }
    store.applied(arrived, applied);
  }

  /**
   * A subject is over on this connection - refused or released.
   *
   * **A gap must not outlive the subject it belonged to.** Left behind, its
   * entry says a whole read is still in flight for a subject that will never
   * answer, and the next real gap's ask is swallowed for the life of the
   * connection.
   */
  end(subject: Subject): void {
    this.resyncing.delete(subjectKey(subject));
  }

  /**
   * The connection dropped: every gap it was waiting on is over.
   *
   * The reconnect re-subscribes every held subject, and that answer is the
   * whole read each gap wanted, so a waiting entry would only suppress the
   * next real gap's ask.
   */
  reset(): void {
    this.resyncing.clear();
  }

  /** One whole read for a subject whose stream skipped, bounded to one at a time. */
  private gap(subject: Subject, store: Store, why: string): void {
    store.gap(why);
    const key = subjectKey(subject);
    if (this.resyncing.has(key)) return;
    this.resyncing.add(key);
    this.host.report(`the ${key} stream skipped a version; asking for one whole read`, { why });
    if (!this.host.refresh(subject, { ask: 'read' })) this.resyncing.delete(key);
  }
}
