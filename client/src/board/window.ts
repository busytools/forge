/**
 * The window: the board drawn for a person, what needs them first.
 *
 * The research the retrofit rests on says a reader of a fleet does not want
 * one card per agent - they want what needs them, what is moving, what is
 * stuck, what is next, and what is waiting in the queue. So this module
 * derives exactly those five regions from the server's own facts, and it
 * derives nothing the server already decided: the marks, the wait, the
 * evidence's verdict and the owner's liveness arrive computed, and this file
 * only orders and words them.
 *
 * **A row's front carries what a person acts on**: a short title, the owner,
 * how long since it moved, and the one reason it waits when it is blocked.
 * The why, the links, the evidence and the history are the row page's, one
 * press away - the window never repeats them on the line.
 */

import { artifactOf, lookAsk, waitAgeSecs, waitAt, waitOnUser } from './view';
import type { BoardWire } from '../wire/board';
import type { BoardRow, Task } from '../wire/home';
import type { SessionSlot } from '../wire/types';

/** The ask kinds a card can be: a look, or one of the four requests. */
export type NeedKind = 'look' | 'decision' | 'clarification' | 'exception' | 'teaching';

/** One card under NEEDS YOU: a look, or an ask with its kind. */
export interface NeedCard {
  id: string;
  kind: NeedKind;
  subject: string;
  /** The ask itself: the request's question, or the look's own sentence. */
  question: string;
  /** A decision's choices; empty for every other kind. */
  options: string[];
  /** A teaching's class: the recurring trouble the lesson settles. */
  class: string | null;
  /** The project orchestrator's own verification, in words, when the row
   *  carries it. Provenance is this field, never text inside `evidence`: the
   *  component draws the marker only when it is set. */
  vouched: string | null;
  /** The bounded excerpt text: the line when no quote rides the card, and
   *  the folded detail when one does. */
  evidence: string | null;
  /** What the gate said about that evidence; `null` for a row with none. */
  evidenceState: 'verified' | 'unchecked' | 'failed' | null;
  /** The artifact the ask points at, when it carries a followable one. */
  artifact: { label: string; href: string } | null;
  owner: string | null;
  /** When the wait began, in epoch seconds: it orders the cards, and backs
   *  the degraded age fallback for a server older than `wait_secs`. */
  at: number;
  age: string;
  /**
   * Why the approve door is held, when it is: a root row with open
   * children cannot close on a look. `null` when approve is offered.
   */
  approveBlocked: string | null;
  /** The owner's live seat, for the discuss door: `null` when the row is
   *  unowned or its owner has no live session behind it. */
  seat: { org: string; project: string; label: string } | null;
  /** The person marked it seen and has not answered. */
  acknowledged: boolean;
  /** The acknowledgement stood unanswered too long: seen and forgotten. */
  forgotten: boolean;
  /** The person's deferral still holds. */
  snoozed: boolean;
  /** The deadline that runs its named default, in epoch seconds. */
  dueAt: number | null;
  /** The named default that runs when the deadline passes. */
  dueDefault: 'escalate' | 'expire' | 'reask' | null;
}

/** The window's attention fact: when the board was last checked, for the
 *  all-clear's evidence. The delta itself is the drive's business now: the
 *  window draws what is, not what changed. */
export interface AttentionView {
  checkedAt: number | null;
}

/** One line under IN FLIGHT: a row a seat is holding. */
export interface FlightRow {
  id: string;
  /** The first clause of the subject, for the line. */
  title: string;
  /** The whole subject, which the row's page reads. */
  subject: string;
  owner: string | null;
  /** Whether the owner has a session behind it. A dead owner is named, never
   *  passed off as holding the row. */
  ownerLive: boolean;
  /** The owner's seat, when the line can open its session. */
  seat: SessionSlot | null;
  /** How long since the row moved, in the board's words. */
  age: string;
}

/** One line under BLOCKED: a row waiting on something that is not the reader. */
export interface BlockedRow {
  id: string;
  title: string;
  subject: string;
  /** What it waits on, in its own terms, naming the seat who clears it where
   *  the wire carries one. */
  waits: string;
  /** The wait's own age, from the wait's start. */
  age: string;
}

/** One row of the ranked ready queue. */
export interface NextRow {
  id: string;
  title: string;
  subject: string;
  /** The estimate (finite) or cadence (standing), as the row words it. */
  measure: string | null;
  standing: boolean;
  /** The row's place in the queue, one-based, as the line's right edge. */
  rank: number;
}

/** One row behind the folded backlog. */
export interface BacklogRow {
  id: string;
  title: string;
  subject: string;
  /** How long since the row moved, in the board's words. */
  age: string;
}

/** One backlog group: an epic and the rows that belong under it. */
export interface BacklogGroup {
  /** The epic's id, or `null` for the rows that belong under none. */
  key: string | null;
  /** The epic's short title, or `no epic`. */
  name: string;
  count: number;
  rows: BacklogRow[];
}

/** The folded backlog: its size and its groups. */
export interface BacklogView {
  total: number;
  groups: BacklogGroup[];
}

export interface WindowView {
  project: string;
  /** `unknown` is a project this snapshot does not carry - never `empty`. */
  state: 'unknown' | 'empty' | 'known';
  needs: NeedCard[];
  flight: FlightRow[];
  blocked: BlockedRow[];
  next: NextRow[];
  backlog: BacklogView;
  /** When it was checked; `null` for a payload older than the field. */
  attention: AttentionView | null;
  counts: {
    /** Rows the server marks in progress. */
    inProgress: number;
    /** Ready and unowned: the queue's own count. */
    ready: number;
    /** Rows waiting on the reader. */
    onYou: number;
  };
}

/** A duration as the board's words: `3h`, `12m`, `45s`. */
export function fmtSecs(secs: number): string {
  if (secs >= 86_400) return `${Math.floor(secs / 86_400)}d`;
  if (secs >= 3_600) return `${Math.floor(secs / 3_600)}h`;
  if (secs >= 60) return `${Math.floor(secs / 60)}m`;
  return `${secs}s`;
}

/** An instant as a wall clock: `14:02`, the reader's own timezone. */
export function clockOf(secs: number): string {
  const at = new Date(secs * 1_000);
  return `${String(at.getHours()).padStart(2, '0')}:${String(at.getMinutes()).padStart(2, '0')}`;
}

/**
 * The most of a subject a line draws before it is shortened.
 *
 * A subject is short by convention now - `tasks__create` states it - but a
 * row written before that convention keeps its whole text, and the line must
 * stay a line. The first clause is drawn and the whole subject rides the
 * line for the row's page.
 */
const TITLE_LIMIT = 72;

/**
 * A subject as the line draws it: its first clause, never a composed title.
 *
 * The cut is the earliest sentence break, spaced hyphen or semicolon that
 * falls inside twice the line's limit - a first clause longer than that is
 * no line either, so the text is cut at a word and ellipsised. Nothing is
 * ever added but the ellipsis, and the full subject is the caller's to keep.
 */
export function shortTitle(subject: string): string {
  const text = subject.trim();
  if (text.length <= TITLE_LIMIT) return text;
  // **The earliest break wins, never the separator kind's order**: a subject
  // whose first clause ends at a hyphen must not be cut later at a period
  // just because periods are checked first.
  let at: number | null = null;
  for (const separator of ['. ', ' - ', '; ']) {
    const found = text.indexOf(separator);
    if (found <= 0 || found > TITLE_LIMIT * 2) continue;
    if (at === null || found < at) at = found;
  }
  if (at !== null) return text.slice(0, at).trimEnd();
  const cut = text.slice(0, TITLE_LIMIT);
  const space = cut.lastIndexOf(' ');
  return `${(space > 24 ? cut.slice(0, space) : cut).trimEnd()}\u{2026}`;
}

/**
 * The words the discuss door sends its owner seat: names the row by its
 * subject and full id, and asks the agent to lead the conversation.
 */
export function discussPrompt(card: Pick<NeedCard, 'subject' | 'id'>): string {
  return `I want to discuss this row: ${card.subject.trim()} (row ${card.id}). Read the row and start the conversation.`;
}

/** The evidence's own state, in the server's three words. */
function evidenceStateOf(task: Task): NeedCard['evidenceState'] {
  const evidence = task.evidence;
  if (evidence === null || evidence === undefined) return null;
  if (evidence.verified_at !== null) return 'verified';
  if (evidence.problem !== null) return 'failed';
  return 'unchecked';
}

/** The core's own end rule, mirrored: a failed or canceled child is terminal. */
function terminal(status: Task['status']): boolean {
  return status === 'completed' || status === 'failed' || status === 'canceled';
}

/** Whether the person's own deferral still holds for `task`. */
export function snoozedNow(task: Task, nowSecs: number): boolean {
  const snooze = task.waiting_on?.snoozed ?? null;
  if (snooze === null) return false;
  if (snooze.until === 'activity') {
    // The stamp and the row's touch are one write; a later touch ends it.
    return task.updated_at.secs_since_epoch <= snooze.since.secs_since_epoch;
  }
  return nowSecs < snooze.until.at.secs_since_epoch;
}

function needCardOf(row: BoardRow, rows: BoardRow[], nowSecs: number): NeedCard | null {
  const task = row.task;
  if (task.status !== 'waiting' || !waitOnUser(task)) return null;
  const wait = task.waiting_on;
  const verification = wait?.verification === true;
  const at = waitAt(task);
  const request = task.request ?? null;
  const artifact = artifactOf(task);
  // The ask says what to do, and a look names the thing to look at through
  // the shared sentence.
  const question = verification
    ? lookAsk(task)
    : request?.question?.trim() ||
      wait?.detail?.trim() ||
      `A decision is waiting on ${task.subject}`;
  // Two holds the core would refuse the press for, drawn instead of a door:
  // a root closes its whole tree on completion and cannot while any child
  // is OPEN, and a completion or approve rests on evidence the gate has
  // verified. **Open is the core's own word**: a failed or canceled child is
  // terminal, so the close no longer waits for it, while the rollup's first
  // number counts completed children only.
  const evidenceState = evidenceStateOf(task);
  const openChildren = rows.filter(
    (child) => child.task.parent === task.id && !terminal(child.task.status),
  ).length;
  const approveBlocked = !verification
    ? null
    : task.parent === null && openChildren > 0
      ? `This row closes its epic: ${openChildren} child ${
          openChildren === 1 ? 'row is' : 'rows are'
        } still open. Close ${openChildren === 1 ? 'it' : 'them'} first.`
      : evidenceState !== 'verified'
        ? 'This row has no verified evidence behind its completion; move it with an evidence claim first.'
        : null;
  const kind: NeedKind = verification ? 'look' : (request?.kind ?? 'decision');
  // The orchestrator's own verification is the line when the row carries
  // one: it is what stands for the artifact the gate could not check. Blank
  // words are not a verification the server would accept, so they read
  // absent. The excerpt then folds behind the same `more`, never dropped.
  const quote = task.evidence?.orchestrator_verified?.trim() ?? '';
  const excerpt = task.evidence?.excerpt?.trim() ?? '';
  return {
    id: task.id,
    kind,
    subject: task.subject,
    question,
    options: kind === 'decision' ? (request?.options ?? []) : [],
    class: request?.class ?? null,
    // Provenance is structural: the quote is its own field and the excerpt
    // stays its own text, so no excerpt can pass itself off as a vouch.
    vouched: quote === '' ? null : quote,
    evidence: excerpt === '' ? null : excerpt,
    evidenceState,
    artifact,
    owner: task.owner === null ? null : task.owner.label,
    at,
    // The server's own wait age: the wait's start, never the row's last
    // edit. Read through the same helper the strip and the chip use, so one
    // ask carries one age across the page.
    age: fmtSecs(waitAgeSecs(row, nowSecs)),
    approveBlocked,
    seat: task.owner === null || !row.owner_live ? null : { ...task.owner },
    acknowledged: wait?.acknowledged_at !== null && wait?.acknowledged_at !== undefined,
    forgotten: row.forgotten === true,
    snoozed: snoozedNow(task, nowSecs),
    dueAt: wait?.due?.at.secs_since_epoch ?? null,
    dueDefault: wait?.due?.default ?? null,
  };
}

/** The rank order the orchestrator would dispatch from: rank, then creation. */
function ordered(rows: BoardRow[]): BoardRow[] {
  return [...rows].sort((a, b) => {
    const rankA = a.task.rank ?? Number.MAX_SAFE_INTEGER;
    const rankB = b.task.rank ?? Number.MAX_SAFE_INTEGER;
    if (rankA !== rankB) return rankA - rankB;
    return a.task.created_at.secs_since_epoch - b.task.created_at.secs_since_epoch;
  });
}

/** The subject of the row an id names, exact first and then by unique prefix. */
function subjectOfId(rows: BoardRow[], id: string): BoardRow | null {
  const exact = rows.find((row) => row.task.id === id);
  if (exact !== undefined) return exact;
  const prefixed = rows.filter((row) => row.task.id.startsWith(id));
  return prefixed.length === 1 ? (prefixed[0] ?? null) : null;
}

/** What a blocked row waits on, in its own terms. */
function waitWords(row: BoardRow, rows: BoardRow[]): string {
  const wait = row.task.waiting_on;
  // **A waiting row with no wait is drawn, not dropped.** Older stores hold
  // them (the core keeps them editable so `tasks__wait` can repair one), and
  // the line says exactly that rather than inventing a reason.
  if (wait === null) return 'waiting - no wait stated';
  if (wait.kind === 'orchestrator') return 'waiting on the orchestrator';
  if (wait.kind === 'resource') return 'waiting on a resource';
  if (wait.kind === 'dependency') {
    if (wait.on.length === 0) return 'waiting on another row';
    const named = wait.on.map((id) => {
      const target = subjectOfId(rows, id);
      if (target === null) return id;
      const owner = target.task.owner === null ? '' : ` (${target.task.owner.label})`;
      return `${shortTitle(target.task.subject)}${owner}`;
    });
    return `waiting on ${named.join(', ')}`;
  }
  return 'waiting';
}

/** A name worth drawing: a string with something in it, else none. */
function spoken(value: string | null | undefined): string | null {
  return value !== null && value !== undefined && value.trim() !== '' ? value : null;
}

/** One line per pending row's backlog group: the epic it belongs under. */
function backlogGroups(pending: BoardRow[], rows: BoardRow[]): BacklogView {
  const byKey = new Map<string | null, BoardRow[]>();
  for (const row of pending) {
    // A row with a parent belongs under it; an epic is its own area's head,
    // so it stands inside its group; a parentless row with no children
    // belongs under none. **`rollup` is the server's has-children fact**, so
    // an epic whose children all moved on keeps its group instead of
    // sliding into `no epic` while they run.
    const key = row.task.parent ?? (row.rollup !== null ? row.task.id : null);
    byKey.set(key, [...(byKey.get(key) ?? []), row]);
  }
  // **A group is named after its rows are gathered**, never after the one
  // that happened to create it: the drawn epic's subject wins, then the
  // `parent_subject` the server sent on any child (an epic canceled or
  // capped out of the read still names its area), then the bare id. A blank
  // name is no name.
  const groups: BacklogGroup[] = [...byKey.entries()].map(([key, held]) => {
    const drawn =
      key === null ? null : spoken(rows.find((row) => row.task.id === key)?.task.subject);
    const sent = held.map((row) => spoken(row.parent_subject)).find((name) => name !== null);
    const name = key === null ? 'no epic' : shortTitle(drawn ?? sent ?? key);
    return {
      key,
      name,
      count: held.length,
      rows: held.map((row) => ({
        id: row.task.id,
        title: shortTitle(row.task.subject),
        subject: row.task.subject,
        age: fmtSecs(row.updated_secs_ago),
      })),
    };
  });
  groups.sort((a, b) => b.count - a.count || a.name.localeCompare(b.name));
  return { total: pending.length, groups };
}

/**
 * `(org, project)`'s window. A project the board's snapshot does not carry is
 * UNKNOWN rather than empty: the page is a route, and a route can be
 * addressed before the first frame lands.
 */
export function windowView(
  board: BoardWire,
  org: string,
  project: string,
  nowSecs: number,
): WindowView {
  const held = board.projects.find(
    (entry) => entry.project.org === org && entry.project.name === project,
  );
  const base: WindowView = {
    project,
    state: 'unknown',
    needs: [],
    flight: [],
    blocked: [],
    next: [],
    backlog: { total: 0, groups: [] },
    attention: null,
    counts: { inProgress: 0, ready: 0, onYou: 0 },
  };
  if (held === undefined) return base;
  const rows = held.rows;
  const wireAttention = held.attention ?? null;
  const attention: AttentionView | null =
    wireAttention === null
      ? null
      : { checkedAt: wireAttention.checked_at?.secs_since_epoch ?? null };

  // NEEDS YOU: looks first - a finished row nobody can close until the
  // reader looks - then every ask by its wait's own age, whichever kinds
  // they are. The rank is age, never the kind's name.
  const needs = rows
    .map((row) => needCardOf(row, rows, nowSecs))
    .filter((card): card is NeedCard => card !== null)
    .sort((a, b) => {
      const lookA = a.kind === 'look' ? 0 : 1;
      const lookB = b.kind === 'look' ? 0 : 1;
      return lookA !== lookB ? lookA - lookB : a.at - b.at;
    });

  const ranked = ordered(rows);

  // IN FLIGHT: one line per row a seat is holding - what it is, who holds
  // it, how long since it moved. A seat holding two rows is two lines; the
  // row is the unit, and the rest of what the seat is doing is its page's.
  const flight: FlightRow[] = ranked
    .filter((row) => row.task.status === 'in_progress')
    .map((row) => ({
      id: row.task.id,
      title: shortTitle(row.task.subject),
      subject: row.task.subject,
      owner: row.task.owner === null ? null : row.task.owner.label,
      ownerLive: row.owner_live,
      seat: row.task.owner === null ? null : { ...row.task.owner },
      age: fmtSecs(row.updated_secs_ago),
    }));

  // BLOCKED: the waits that are not the reader's - another row, a resource,
  // the orchestrator's answer, or a wait nobody has stated yet. A row waiting
  // on the reader is a NEEDS YOU card, never repeated here, and every other
  // waiting row lands here so none is dropped off the window.
  const blocked: BlockedRow[] = ranked
    .filter((row) => row.task.status === 'waiting' && !waitOnUser(row.task))
    .map((row) => ({
      id: row.task.id,
      title: shortTitle(row.task.subject),
      subject: row.task.subject,
      waits: waitWords(row, rows),
      // A stated wait is aged from its own start; a row with no wait has no
      // such start, so its line carries the server's last-move age instead.
      age: fmtSecs(row.task.waiting_on === null ? row.updated_secs_ago : waitAgeSecs(row, nowSecs)),
    }));

  // NEXT: the ranked ready queue the orchestrator dispatches from. The mark
  // is defined on pending rows only; a `tasks_changed` frame swaps the task
  // in and keeps the prior marks until the board patch lands, so the status
  // is required here or a moved row would draw in the queue and its lane at
  // once.
  const next: NextRow[] = ranked
    .filter((row) => row.task.status === 'pending' && row.marks.ready && row.task.owner === null)
    .map((row, at) => ({
      id: row.task.id,
      title: shortTitle(row.task.subject),
      subject: row.task.subject,
      measure: row.task.estimate?.words ?? row.task.cadence?.words ?? null,
      standing: row.task.kind === 'standing',
      rank: at + 1,
    }));
  const queued = new Set(next.map((row) => row.id));

  // THE BACKLOG: everything pending that is not the queue - the fold the
  // reader opens when the queue is not where their row is.
  const pending = ranked.filter((row) => row.task.status === 'pending' && !queued.has(row.task.id));

  return {
    project,
    state: rows.length === 0 ? 'empty' : 'known',
    needs,
    flight,
    blocked,
    next,
    backlog: backlogGroups(pending, rows),
    attention,
    counts: {
      inProgress: flight.length,
      ready: next.length,
      onYou: needs.length,
    },
  };
}
