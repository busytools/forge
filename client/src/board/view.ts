/**
 * One project's board, gathered from the board's snapshot and nothing else.
 *
 * Its cards carry the server's own marks, and this module only decides what a
 * reader sees - the lanes, the order inside them, the words on a card.
 * Nothing here re-derives a fact; the home's snapshot supplies the seats and
 * the `onYou` count beside them.
 */

import { followable } from '../home/view';
import type { BoardWire } from '../wire/board';
import type { BoardRow, Disposition, HomeWire, Task, TaskStatus } from '../wire/home';

/** One row a drawer's door opens: a blocker or a blocked waiter. */
export interface RowDoor {
  id: string;
  label: string;
  who: string | null;
  opens: boolean;
}

/** The drawn lanes, in the order the board draws and its keyboard walks
 *  them: each status and the word the board calls its lane. */
const DRAWN_LANES = [
  ['pending', 'Backlog'],
  ['waiting', 'Waiting'],
  ['in_progress', 'In progress'],
] as const;

/** The lane each drawn status sits in, and the word the board calls it. */
const DRAWN_LANE_NAMES: ReadonlyMap<TaskStatus, string> = new Map(DRAWN_LANES);

/** The word the board calls a row's lane: its drawn lane's name, else the state. */
function laneNameOf(status: TaskStatus): string {
  return DRAWN_LANE_NAMES.get(status) ?? status;
}

/** One drawn row as a door onto its card. */
function doorOf(entry: BoardRow): RowDoor {
  return {
    id: entry.task.id,
    label: `${laneNameOf(entry.task.status)} \u{b7} ${entry.task.subject}`,
    who: entry.task.owner === null ? null : entry.task.owner.label,
    opens: true,
  };
}

/** The drawn rows indexed by id, first occurrence winning. */
function drawnIndex(rows: BoardRow[]): Map<string, BoardRow> {
  const drawn = new Map<string, BoardRow>();
  for (const entry of rows) {
    if (DRAWN_LANE_NAMES.has(entry.task.status) && !drawn.has(entry.task.id)) {
      drawn.set(entry.task.id, entry);
    }
  }
  return drawn;
}

/** One row's doors from a prebuilt index of the drawn rows by id. */
function doorsFor(ids: string[], drawn: ReadonlyMap<string, BoardRow>): RowDoor[] {
  return ids.map((id) => {
    const entry = drawn.get(id);
    return entry === undefined ? { id, label: id, who: null, opens: false } : doorOf(entry);
  });
}

/**
 * The doors a row's wait or its blocks name, resolved by exact id against
 * the rows the board draws: a row in a drawn lane is a door onto its card,
 * and any other id (ended, or not carried at all) is a plain label with its
 * raw id.
 */
export function rowDoors(ids: string[], rows: BoardRow[]): RowDoor[] {
  return doorsFor(ids, drawnIndex(rows));
}

/** The rank order the server dispatches from: rank first, then creation. */
function orderedRows(rows: BoardRow[]): BoardRow[] {
  return [...rows].sort((a, b) => {
    const rankA = a.task.rank ?? Number.MAX_SAFE_INTEGER;
    const rankB = b.task.rank ?? Number.MAX_SAFE_INTEGER;
    if (rankA !== rankB) return rankA - rankB;
    return a.task.created_at.secs_since_epoch - b.task.created_at.secs_since_epoch;
  });
}

/** A child row as its parent's task list draws it, labelled with its lane's word. */
function childDoor(entry: BoardRow): { id: string; label: string } {
  return {
    id: entry.task.id,
    label: `${laneNameOf(entry.task.status)} \u{b7} ${entry.task.subject}`,
  };
}

/** The ordered rows indexed by their parent, each parent's children in that order. */
function childrenIndex(ordered: BoardRow[]): Map<string, BoardRow[]> {
  const byParent = new Map<string, BoardRow[]>();
  for (const entry of ordered) {
    const parent = entry.task.parent;
    if (parent === null) continue;
    const list = byParent.get(parent);
    if (list === undefined) byParent.set(parent, [entry]);
    else list.push(entry);
  }
  return byParent;
}

/** A parent's own tasks, in the queue's order, each labelled with its lane's word. */
export function rowChildren(id: string, rows: BoardRow[]): { id: string; label: string }[] {
  return (childrenIndex(orderedRows(rows)).get(id) ?? []).map(childDoor);
}

/** One card on the board, resolved for the markup. */
export interface BoardCardView {
  id: string;
  subject: string;
  /** What the first line says: the active form while it runs, else the subject. */
  display: string;
  /** A row's parent subject, for a child card's meta line. */
  epic: string | null;
  /** The parent's id, so the child's pill can jump to it. */
  epicId: string | null;
  /**
   * A parent's own tasks, in the queue's order, each labelled with its
   * lane's word - the list the row's page draws, each row a door that lands
   * on its card.
   */
  children: { id: string; label: string }[];
  /**
   * The rows this row's dependency wait names, each a door onto its card; a
   * blocker the board does not draw is a plain label with its raw id.
   */
  blockers: RowDoor[];
  /**
   * The live rows waiting directly on this row, each a door onto its card; a
   * waiter the board does not draw is a plain label with its raw id.
   */
  blocks: RowDoor[];
  status: TaskStatus;
  owner: string | null;
  /** The owner picker's initial: `orchestrator` is one person here, so one
   *  letter. */
  initials: string;
  /** The measure line's own words: worked, against the estimate where it has one. */
  time: string;
  estimate: string | null;
  /** How far worked runs against the estimate: 0-1 for the rule under it. */
  ratio: number;
  /** Past the estimate, or past 1.5x of it - the rule takes the tone. */
  tone: 'over' | 'bad' | null;
  /** What the row's marks say, in words: overdue, no movement, on you... */
  chips: { label: string; tone: 'bad' | 'warn' | 'blue' | 'dim'; title?: string }[];
  /** The references it carries, as short labels with a href when followable. */
  links: { label: string; href: string | null }[];
  /** A parent's children: `done/total`. */
  rollup: string | null;
  /** When the row last moved, in epoch seconds: the page ticks it live. */
  updatedAt: number;
}

/** One lane: a state, its cards in rank order. */
export interface LaneView {
  key: TaskStatus;
  name: string;
  count: number;
  cards: BoardCardView[];
}

/** Where a drag put a card, until the server's own snapshot catches up. */
export interface PendingMove {
  to: TaskStatus;
  /** The row it should sit above in the target lane, or nothing for the end. */
  before: string | null;
  /**
   * Whether the drop asked for a POSITION. A drag does on both its paths -
   * a re-order inside a lane, and a move across one carrying its `place` -
   * while a keyboard lane step asks only for the state, so its place is not
   * demanded when the wire answers.
   */
  ranked: boolean;
  /** When the edit went, in epoch millis: the page's own bound on waiting. */
  at: number;
}

/**
 * The lanes with the reader's own drags already applied. A drop is
 * immediate on the page - a card that waits seconds for the server's
 * snapshot reads as a drag that failed - so the card is placed here at
 * once and the wire overwrites it when it lands.
 */
export function applyMoves(lanes: LaneView[], moves: Record<string, PendingMove>): LaneView[] {
  const cards = new Map(lanes.flatMap((lane) => lane.cards).map((card) => [card.id, card]));
  return lanes.map((lane) => {
    const staying = lane.cards.filter((card) => (moves[card.id]?.to ?? card.status) === lane.key);
    const arriving = Object.entries(moves)
      .filter(([id, move]) => move.to === lane.key && cards.get(id)?.status !== lane.key)
      .map(([id, move]) => ({ card: cards.get(id), move }))
      .filter(
        (entry): entry is { card: BoardCardView; move: PendingMove } => entry.card !== undefined,
      )
      .filter((entry) => !lane.cards.some((card) => card.id === entry.card.id));
    for (const { card, move } of arriving) {
      const at =
        move.before === null ? staying.length : staying.findIndex((c) => c.id === move.before);
      staying.splice(at === -1 ? staying.length : at, 0, card);
    }
    // A card re-ordered inside its own lane takes the drop position too.
    for (const [id, move] of Object.entries(moves)) {
      if (move.to !== lane.key || move.before === null) continue;
      const from = staying.findIndex((card) => card.id === id);
      if (from === -1) continue;
      const [card] = staying.splice(from, 1);
      if (card === undefined) continue;
      const at = staying.findIndex((c) => c.id === move.before);
      staying.splice(at === -1 ? staying.length : at, 0, card);
    }
    return { ...lane, count: staying.length, cards: staying };
  });
}

/**
 * Whether the wire's own answer has the moved row where the drop put it.
 *
 * **What the drop ASKED FOR is what confirms it.** A re-order inside a lane
 * keeps the row's status, so a status-only test called every re-order landed
 * on the next tick and the card snapped back to the order the server still
 * held - the place is what that drop asked for. A drag across a lane carries
 * its place too, so both ask for it; a keyboard lane step asks for the state
 * alone, so the place is NOT demanded there - demanding it would call the
 * step a failure the core never made. A row the wire does not carry at all is
 * not landed either - the core may have archived it.
 */
export function landed(rows: BoardRow[], id: string, want: PendingMove): boolean {
  if (!rows.some((entry) => entry.task.id === id && entry.task.status === want.to)) return false;
  if (!want.ranked) return true;
  const lane = rows
    .filter((entry) => entry.task.status === want.to)
    .sort((a, b) => {
      const rankA = a.task.rank ?? Number.MAX_SAFE_INTEGER;
      const rankB = b.task.rank ?? Number.MAX_SAFE_INTEGER;
      if (rankA !== rankB) return rankA - rankB;
      return a.task.created_at.secs_since_epoch - b.task.created_at.secs_since_epoch;
    })
    .map((entry) => entry.task.id);
  const at = lane.indexOf(id);
  return at !== -1 && (lane[at + 1] ?? null) === want.before;
}

/**
 * An exception's four disposals, enumerated as the core's are.
 *
 * **The table is exhaustive on purpose**: a disposition added to the core's
 * `Disposition` leaves a key missing here and the build fails, rather than
 * this copy quietly offering one door fewer.
 */
const DISPOSITION_TABLE = {
  retry: true,
  rescope: true,
  drop: true,
  diagnose: true,
} satisfies Record<Disposition, true>;

export const DISPOSITIONS: readonly Disposition[] = Object.keys(DISPOSITION_TABLE) as Disposition[];

/** One row waiting on the user, as the strip draws it. */
export interface WaitingView {
  id: string;
  subject: string;
  owner: string | null;
  /** The verify gate, or a question the thread raised. */
  verification: boolean;
  /** The ask's kind; `null` for a look and for a row written before the
   *  record - both answer by their own door. */
  kind: 'decision' | 'clarification' | 'exception' | 'teaching' | null;
  /** A decision's enumerated options; empty for every other kind. */
  options: string[];
  /** A teaching's class, shown beside the ask. */
  teachingClass: string | null;
  /** The card's title: the ask's own words, else the state's sentence. */
  ask: string;
  /** The row's references, as doors, beside the ask. */
  links: { label: string; href: string | null }[];
  /** The artifact a look points at, when the row carries a followable one. */
  artifact: { label: string; href: string } | null;
  /** How long it has waited. */
  age: string;
  /**
   * Whether the row is a ROOT. Only a root's completion closes a tree, so
   * only a root can be refused for what its children are doing.
   */
  root: boolean;
  /**
   * How many of the row's children are not TERMINAL - the core's own word for
   * `Completed | Failed | Canceled`, and the set its close rule counts. A
   * root cannot complete while any child is non-terminal, so an approve
   * offered over one would be a press the core refuses; the strip says so
   * instead, and withholds the control.
   */
  open: number;
  /** The row's children as the server counted them: `completed/total`. */
  rollup: string | null;
}

/**
 * Whether a status is an end. **The core's own rule** (`is_terminal` in
 * `forge-workspace/src/tasks.rs`), mirrored because the strip has to know
 * which children a root's close would still be refused over - a failed or
 * canceled child is not a child the close waits for.
 */
function terminal(status: TaskStatus): boolean {
  return status === 'completed' || status === 'failed' || status === 'canceled';
}

export interface BoardView {
  name: string;
  org: string;
  /**
   * The header's own read of the board. `rows` is what this read drew and
   * `rowsTotal` is the server's live count before its row cap, so the two
   * differ only on a truncated board.
   */
  read: { onYou: number; rows: number; rowsTotal: number; running: number };
  lanes: LaneView[];
  waiting: WaitingView[];
  /** Whether the snapshot carries this project at all. */
  known: boolean;
  /** Whether the project holds no live rows at all. */
  empty: boolean;
}

/** A duration as the board's words: `3h`, `12m`, `45s`. */
export function fmtSecs(secs: number): string {
  if (secs >= 3_600) return `${Math.floor(secs / 3_600)}h`;
  if (secs >= 60) return `${Math.floor(secs / 60)}m`;
  return `${secs}s`;
}

/**
 * Whether a row's wait is the READER's: an ask on the user, or a look park on a row
 * carrying its own `verify: 'user'`. The gate is minted on the row, never
 * inherited from its epic (#2423), so a verification wait an inherited gate
 * left behind is a plain wait, not an ask on the reader.
 */
export function waitOnUser(task: Task): boolean {
  const wait = task.waiting_on;
  if (wait === null) return false;
  return wait.verification ? task.verify === 'user' : wait.kind === 'user';
}

/** The instant a row's wait began: the wait's own stamp, else the row's touch. */
export function waitAt(task: Task): number {
  return task.waiting_on?.since?.secs_since_epoch ?? task.updated_at.secs_since_epoch;
}

/**
 * A row's wait age in the page's own terms: the server's anchored
 * `wait_secs`, advanced from the row's landing (`clock.ts`). Every surface -
 * the strip, the chip and the NEEDS YOU card - reads it through here, so one
 * ask cannot carry two ages on one page.
 *
 * A row from a server older than the field falls back to the page's clock
 * against the wait's own start. That path is NOT skew-proof, so the one-age
 * invariant holds on a current server only; it is still the same expression
 * on every surface, and the wait's start is the age the figure means.
 */
export function waitAgeSecs(row: BoardRow, nowSecs: number): number {
  return row.wait_secs ?? Math.max(0, nowSecs - waitAt(row.task));
}

/** The chips a row's marks and its wait imply, in reading order. */
function chipsOf(row: BoardRow, nowSecs: number): BoardCardView['chips'] {
  const task = row.task;
  const marks = row.marks;
  const chips: BoardCardView['chips'] = [];
  if (task.waiting_on !== null) {
    const wait = task.waiting_on;
    chips.push(
      waitOnUser(task)
        ? { label: 'waiting on you', tone: 'warn' }
        : wait.kind === 'dependency'
          ? wait.on.length > 1
            ? { label: `on ${wait.on.length} rows`, tone: 'warn' }
            : { label: `on ${wait.on[0] ?? 'another row'}`, tone: 'warn' }
          : wait.kind === 'resource'
            ? { label: 'waiting on a resource', tone: 'warn' }
            : wait.kind === 'orchestrator'
              ? { label: 'waiting on the orchestrator', tone: 'warn' }
              : // A kind this client is older than keeps a chip rather than
                // vanishing: a server adding a kind is drawn plainly until
                // this page learns its words (the skew rule's fallback).
                { label: 'waiting', tone: 'warn' },
    );
    if (marks.overdue) {
      // The wait's own age, from the server: an edit on a waiting row moves
      // its last touch, and the wait did not restart.
      chips.push({
        label: `waiting ${fmtSecs(waitAgeSecs(row, nowSecs))}`,
        tone: 'bad',
      });
    }
  }
  if (marks.overdue && task.waiting_on === null) chips.push({ label: 'overdue', tone: 'bad' });
  if (marks.stale && task.waiting_on === null) {
    chips.push(
      row.owner_live
        ? { label: `no change ${fmtSecs(row.updated_secs_ago)}`, tone: 'dim' }
        : { label: 'owner gone', tone: 'bad' },
    );
  }
  if (row.blocks.length > 0) {
    chips.push({
      label: `blocks ${row.blocks.length}`,
      tone: 'blue',
      title: `${row.blocks.length} ${row.blocks.length === 1 ? 'row waits' : 'rows wait'} on this one`,
    });
  }
  if (marks.in_review) chips.push({ label: 'in review', tone: 'blue' });
  if ((task.attested ?? null) !== null)
    chips.push({ label: 'orchestrator attested', tone: 'blue' });
  if (marks.to_close) chips.push({ label: 'to close', tone: 'blue' });
  if (task.reserved === 'user') chips.push({ label: 'reserved for you', tone: 'dim' });
  return chips;
}

/**
 * The sentence a wait's card says when it states no ask of its own: the
 * state, in the reader's terms. A seeded or legacy wait keeps this.
 */
export function waitSentence(task: Task): string {
  const wait = task.waiting_on;
  if (wait === null) return 'Waiting.';
  if (waitOnUser(task) && wait.verification) {
    return 'This row is finished and waits on your approval.';
  }
  if (waitOnUser(task)) {
    switch (task.request?.kind) {
      case 'clarification':
        return 'A question is waiting on your answer.';
      case 'exception':
        return 'A fault is waiting on your disposition.';
      case 'teaching':
        return 'A recurring trouble is waiting on your lesson.';
      case 'decision':
      case undefined:
        return 'A decision is waiting on you.';
    }
  }
  if (wait.kind === 'dependency') {
    if (wait.on.length > 1) return `Waiting on ${wait.on.length} tasks.`;
    return `Waiting on ${wait.on[0] ?? 'another row'}.`;
  }
  if (wait.kind === 'resource') return 'Waiting on a resource.';
  if (wait.kind === 'orchestrator') {
    // A question-bearing wait is the answer shape; a questionless one is the
    // hand-over shape, custody of the cut held to its merge or close.
    const question = wait.question?.trim() ?? '';
    return question !== ''
      ? "Waiting on the orchestrator's answer."
      : 'Handed over to the orchestrator, waiting on the cut to land.';
  }
  return 'Waiting.';
}

/**
 * How many blockers a multi-blocker dependency wait must see end, in words.
 * Callers draw it only for a wait naming more than one blocker.
 */
export function blockerNote(count: number): string {
  if (count === 2) return 'both must end before this row is released';
  if (count === 3) return 'all three must end before this row is released';
  return `all ${count} must end before this row is released`;
}

/** The sentence a look leads with, shared by the strip, the row page and the window. */
export function lookAsk(task: Task): string {
  const artifact = artifactOf(task);
  const looked = artifact === null ? task.subject.trim() || 'this row' : artifact.label;
  return `Approve ${looked} or say what to change`;
}

/**
 * The ask a waiting row states, in its own words: an orchestrator wait's
 * question, a look's approve sentence, a user ask's request question, else
 * the wait's own detail, else the row's detail, else the trimmed subject for
 * a wait on the user. Only a wait on the user speaks its request question:
 * an answered ask whose row now waits on something else still carries the
 * old request on the record. Empty when none, so the caller can fall back to
 * the state's sentence.
 */
export function waitAskWords(task: Task): string {
  const wait = task.waiting_on;
  if (wait === null) return '';
  const question = wait.kind === 'orchestrator' ? (wait.question?.trim() ?? '') : '';
  if (question !== '') return question;
  if (waitOnUser(task)) {
    if (wait.verification) return lookAsk(task);
    const asked = task.request?.question?.trim() ?? '';
    if (asked !== '') return asked;
  }
  const waitDetail = wait.detail?.trim() ?? '';
  if (waitDetail !== '') return waitDetail;
  const rowDetail = task.detail?.trim() ?? '';
  if (rowDetail !== '') return rowDetail;
  if (waitOnUser(task)) {
    const subject = task.subject.trim();
    if (subject !== '') return subject;
  }
  return '';
}

/** The ask as a card or a row page leads with it, sentence included. */
export function waitAsk(task: Task): string {
  const words = waitAskWords(task);
  return words !== '' ? words : waitSentence(task);
}

/**
 * The artifact a look points at, where the row carries one: the first
 * followable PR or path link. A look's ask usually names a mock, an
 * approach or a view, and the reader should reach it in one press.
 */
export function artifactOf(task: Task): { label: string; href: string } | null {
  const link = task.links.find(
    (candidate) =>
      (candidate.kind === 'pr' || candidate.kind === 'path') &&
      followable(candidate.target) !== null,
  );
  if (link === undefined) return null;
  const href = followable(link.target);
  if (href === null) return null;
  return { label: link.label ?? shortTarget(link.target), href };
}

/** The links a row shows: short labels, with a href when the target is a URL. */
function linksOf(task: Task): BoardCardView['links'] {
  return task.links.map((link) => ({
    label: link.label ?? shortTarget(link.target),
    href: followable(link.target),
  }));
}

/** A bare target as a short label: its last path segment. */
function shortTarget(target: string): string {
  const trimmed = target.replace(/\/+$/, '');
  const parts = trimmed.split('/');
  return parts[parts.length - 1] ?? trimmed;
}

/** The lane a card belongs to: one lane per state, named as the state is. */
/** One card, resolved. */
function cardView(
  row: BoardRow,
  nowSecs: number,
  epic: string | null,
  children: { id: string; label: string }[],
  blockers: RowDoor[],
  blocks: RowDoor[],
): BoardCardView {
  const task = row.task;
  const estimate = task.estimate;
  const ratio =
    estimate === null || estimate.secs <= 0 ? 0 : Math.min(1, row.worked_secs / estimate.secs);
  const tone =
    estimate === null || estimate.secs <= 0
      ? null
      : row.worked_secs > estimate.secs * 1.5
        ? 'bad'
        : row.worked_secs > estimate.secs
          ? 'over'
          : null;
  return {
    id: task.id,
    subject: task.subject,
    display:
      task.status === 'in_progress' && task.active_form !== null && task.active_form !== ''
        ? task.active_form
        : task.subject,
    epic,
    epicId: task.parent,
    children,
    blockers,
    blocks,
    status: task.status,
    owner: task.owner === null ? null : task.owner.label,
    initials: (task.owner === null || task.owner.label === '' ? '?' : task.owner.label)
      .slice(0, 1)
      .toUpperCase(),
    time:
      estimate === null
        ? `worked ${fmtSecs(row.worked_secs)}`
        : `worked ${fmtSecs(row.worked_secs)} / ${estimate.words}`,
    estimate: estimate === null ? null : estimate.words,
    ratio,
    tone,
    chips: chipsOf(row, nowSecs),
    links: linksOf(task),
    rollup: row.rollup === null ? null : `${row.rollup[0]}/${row.rollup[1]}`,
    updatedAt: task.updated_at.secs_since_epoch,
  };
}

/**
 * `(org, project)`'s board: cards in lanes by state, rank order inside each,
 * and the rows waiting on the user in the strip above. A project the snapshot
 * does not carry is UNKNOWN rather than empty - a route can be addressed
 * before the first frame lands, and a board with an active create line for a
 * project this forge does not hold invites a row against nothing.
 */
export function boardView(
  wire: HomeWire,
  board: BoardWire,
  org: string,
  project: string,
  nowSecs: number = Math.floor(Date.now() / 1_000),
): BoardView {
  const row = board.projects.find(
    (entry) => entry.project.org === org && entry.project.name === project,
  );
  // The fleet row is where the server's own count of the board lives.
  const fleet = wire.fleet.find((entry) => entry.project === project);
  // The drawn order, which the keyboards' left/right walks: the pool of
  // everything not yet started leads, then the lane that wants the reader,
  // then the work. `pending` reads Backlog - the state never had a name of
  // its own on this page, and the pool is what it is.
  //
  // **Live work only.** A terminal row leaves the bulk board at once (the
  // read drops it), so a Completed, Failed or Canceled lane here would
  // draw empty forever; finished work is the `archived` toggle's.
  const lanes = DRAWN_LANES.map(([key, name]) => ({
    key,
    name,
    count: 0,
    cards: [] as BoardCardView[],
  }));
  if (row === undefined) {
    return {
      name: project,
      org,
      read: { onYou: 0, rows: 0, rowsTotal: 0, running: 0 },
      lanes,
      waiting: [],
      known: false,
      empty: false,
    };
  }
  // The rank order the server would dispatch from: rank first, then
  // creation, so an unranked row sorts after the ranked ones.
  const ordered = orderedRows(row.rows);
  // **One pass per lookup, not one per card**: the subjects, children and
  // doors are indexed once and each card resolves against the indexes.
  const byId = new Map<string, BoardRow>();
  for (const entry of ordered) {
    if (!byId.has(entry.task.id)) byId.set(entry.task.id, entry);
  }
  const drawn = drawnIndex(ordered);
  const byParent = childrenIndex(ordered);
  const subjectOf = (parent: string | null): string | null =>
    parent === null ? null : (byId.get(parent)?.task.subject ?? null);
  for (const entry of ordered) {
    const target = lanes.find((lane) => lane.key === entry.task.status);
    if (target === undefined) continue;
    target.cards.push(
      cardView(
        entry,
        nowSecs,
        subjectOf(entry.task.parent),
        (byParent.get(entry.task.id) ?? []).map(childDoor),
        entry.task.waiting_on?.kind === 'dependency'
          ? doorsFor(entry.task.waiting_on.on, drawn)
          : [],
        doorsFor(entry.blocks, drawn),
      ),
    );
  }
  for (const lane of lanes) lane.count = lane.cards.length;
  const waiting = ordered
    .filter((entry) => entry.task.status === 'waiting' && waitOnUser(entry.task))
    .map((entry) => {
      const artifact =
        entry.task.waiting_on?.verification === true && waitOnUser(entry.task)
          ? artifactOf(entry.task)
          : null;
      return {
        id: entry.task.id,
        subject: entry.task.subject,
        owner: entry.task.owner === null ? null : entry.task.owner.label,
        verification: entry.task.waiting_on?.verification === true,
        kind:
          entry.task.waiting_on?.verification === true ? null : (entry.task.request?.kind ?? null),
        options: entry.task.request?.options ?? [],
        teachingClass: entry.task.request?.class ?? null,
        // The ask leads with an orchestrator wait's question; for a wait on
        // the user, a look's approve sentence and the request's question;
        // else the wait's own detail, else the row's detail, else the
        // trimmed subject for a wait on the user - else the state's
        // sentence. A blank detail is no detail: a send-back that once
        // appended nothing must not turn into an empty ask.
        ask: waitAsk(entry.task),
        // The artifact is a reference the row already carries, presented once:
        // the door is its only showing, so the links line keeps the others.
        links: linksOf(entry.task).filter(
          (link) => artifact === null || link.href !== artifact.href,
        ),
        artifact,
        // The wait's own age, never the row's last edit: a wait that gained a
        // link or a park is no younger a wait. The figure is the same
        // anchored one the card and the chip draw, so one ask cannot carry
        // two ages on one page.
        age: fmtSecs(waitAgeSecs(entry, nowSecs)),
        root: entry.task.parent === null,
        // Counted from the rows themselves, NOT from the rollup: the rollup's
        // first number counts completed children, and a failed or canceled
        // child is one the close no longer waits for.
        open: (byParent.get(entry.task.id) ?? []).filter((child) => !terminal(child.task.status))
          .length,
        rollup: entry.rollup === null ? null : `${entry.rollup[0]}/${entry.rollup[1]}`,
      };
    });
  return {
    name: project,
    org,
    read: {
      onYou: fleet?.waiting_on_user ?? 0,
      rows: row.rows.length,
      // The server's own live count, before its row cap: a payload older
      // than the field (or one that never had it) draws the rows it sent.
      rowsTotal: typeof row.rows_total === 'number' ? row.rows_total : row.rows.length,
      running: lanes.find((lane) => lane.key === 'in_progress')?.count ?? 0,
    },
    lanes,
    waiting,
    known: true,
    empty: row.rows.length === 0,
  };
}
