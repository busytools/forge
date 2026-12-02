/**
 * The home's reads gathered into the shape its markup wants - the client half
 * of the gather the view this client replaced performed.
 *
 * Pure, so a test can build a fleet by hand. Everything here comes from the
 * snapshot, and the only states this file makes for itself are `stateOf`'s
 * promotions - the cases a state read from the wire alone would disagree
 * with that view about, silently, the first time one of them turned.
 *
 * Every cell the server's own home draws is drawn from the snapshot: whether
 * an account would bind crosses on `ProjectWire`, as do the unseen marks and
 * the forge version. A row's own working tree crosses on the ROW, because a
 * project has one read and a seat has its own. The task a seat holds and the
 * schedules a project keeps are the board's own read (#2517), passed in by
 * the page that draws them.
 */

import { displayAddress } from '../connect/attempt';
import { railCounts, stalePlugins } from '../extensions/view';
import { hrefFor, hrefForSlot } from '../routes';
import type { BoardWire } from '../wire/board';
import type { ExtensionsRead } from '../wire/extensions';
import type { ServiceReport } from '../wire/fleet';
import type {
  AgentRow,
  AttentionRow,
  BoardRow,
  Gate,
  HomeWire,
  Lifecycle,
  MissRow,
  PendingKind,
  ProjectWire,
  Task,
  TaskStatus,
  WireTime,
  WorkState,
} from '../wire/home';
import type { DictateFailure, DictateModelState, EngineName, SessionSlot } from '../wire/types';

/** How loud a band card is. */
export type Tone = 'ready' | 'warn' | 'bad' | 'off';

/** One card in the system band. Quiet until it is not. */
export interface BandCard {
  title: string;
  tone: Tone;
  value: string;
  detail: string;
  /**
   * Where the card opens, when it opens anywhere.
   *
   * The dictation card is the way into the models page and the extensions
   * card into the extensions page: the band is where a reader looks for
   * each, and the page is what draws it. The rest are facts about this
   * forge and open nothing.
   */
  href: string | null;
}

/**
 * The state a row draws: the core's lifecycle the snapshot carries, plus the
 * states that are not the core's to know.
 */
export type RowState =
  | { kind: 'lifecycle'; lifecycle: Lifecycle }
  /** A turn finished on a seat this view was not showing. */
  | { kind: 'unseen' }
  /** A seat whose newest turn failed, which the reader has not been shown. */
  | { kind: 'failed-turn' }
  /**
   * A seat a session ENDED on, which the reader has not been shown since:
   * the mark is the death's, and the lifecycle the row carries still reads
   * the truth about now - the seat may be back up and working.
   */
  | { kind: 'died' }
  /** A project nothing has ever run in. */
  | { kind: 'never-started' };

/** A row's task, with the artifact it produced. */
export interface TaskCell {
  subject: string;
  chip: string;
  artifact: string | null;
}

/** One row: the same shape for a lead and for a worker. */
export interface Row {
  slot: { org: string; project: string; label: string };
  state: RowState;
  name: string;
  /** The branch and the count, from the seat's own tree. */
  place: { branch: string | null; files: string | null };
  /**
   * The seat's own tree, home-shortened, when the worker runs somewhere
   * other than its project's directory. The row names it so a worker a lead
   * pointed at a sibling repo reads as expected rather than as a worker
   * whose branch and directory do not match its project's.
   */
  tree: string | null;
  /**
   * Why the seat's tree could not be read, or `null` when it could or when
   * forge holds no tree for the seat at all.
   */
  gate: string | null;
  task: TaskCell | null;
  pending: PendingKind | null;
  /** The waits on the person this seat holds: the mark, and the list behind it. */
  waits: AttentionRow[];
  reason: string | null;
  /**
   * The heal a restarting seat is between: the attempt and the cap, when
   * the seat named one. `null` for every other state.
   */
  heal: { attempt: number; attempts: number | null } | null;
  lastActivity: WireTime | null;
  /**
   * When the seat's newest turn failed, as this view's wire left it: `null`
   * once the view has shown the seat since. Carried whole rather than as the
   * promoted state, so a reader of the row can tell a failed turn from a
   * session that failed to spawn.
   */
  failedTurn: WireTime | null;
  /**
   * The engine the seat's last launch resolved, or `null` while the seat
   * holds no launch record. The rail marks a row running a non-default
   * engine and draws nothing otherwise, so a default seat reads exactly as
   * it did before the mark existed.
   */
  engine: EngineName | null;
}

/** One project's rows: the lead, and its workers under it. */
export interface ProjectRows {
  lead: Row;
  workers: Row[];
  /** Whether anything has ever started here, which is what a refusal needs. */
  started: boolean;
  /** The project's waits on the person, which its mark counts and its popover lists. */
  waits: AttentionRow[];
}

interface Header {
  liveAgents: number;
  /**
   * Every project's tasks added up, which is the fleet's total: each fleet row
   * carries its project's own count, so the sum is the server's - not a count
   * of what happens to be on screen. **`null` when the fleet could not be
   * read**: a `0` there is the same lie the refused fleet section exists to
   * stop, drawn one line higher.
   */
  tasks: number | null;
  projects: number;
  installed: string | null;
  /** The version to name when npm has a newer one than the installed CLI. */
  update: string | null;
  /** The forge build serving the socket, drawn as the header's `server` pair. */
  version: string;
}

interface HomeView {
  header: Header;
  /**
   * The core's held service status, which the banner above the band draws -
   * `null` when the core holds none. It comes off the snapshot rather than
   * the update stream, so a client attaching after the report was raised
   * still draws it.
   */
  upstream: ServiceReport | null;
  band: BandCard[];
  /**
   * The fleet: one row per project and nothing mixed, so the home is a
   * glance and a project's world is its own board. A row's strongest
   * seat state rides its mark; the counts and the named misses ride
   * beside it.
   */
  fleet: FleetViewRow[];
  /**
   * Why the fleet's task-derived values could not be read, in the server's
   * own words, or `null` when they could. The page draws this above the
   * rows, which still ride the snapshot with every seat fact and door: only
   * the counts are unknown, so the rows are not withdrawn with them.
   */
  fleetRefused: string | null;
}

/** One fleet row, as the home draws it. */
export interface FleetViewRow {
  org: string;
  name: string;
  /** Where the board control opens: the project's own board. */
  href: string;
  /**
   * Where the row ITSELF opens: the project's lead in chat. The whole row's
   * area is this link - the way in before the fleet row replaced the
   * per-seat rows, kept - and the controls with targets of their own (each
   * seat, the board) ride above it. A project with no live seat still reads
   * its own slot: the session page there draws its start, and the row's
   * click begins it, the way-in the rail of the view this client replaced
   * gave a sleeping seat.
   */
  leadHref: string;
  /** The strongest seat state, drawn with the same `Mark` a seat row uses. */
  state: RowState;
  /** The project's decision waits, which its mark lists and its popover draws. */
  waits: AttentionRow[];
  /**
   * A seat between heal attempts, in words: `w1 restarting (1 of 3)`. The
   * row says what is happening while forge brings the seat back.
   */
  restart: string | null;
  place: { branch: string | null; files: string | null };
  gate: string | null;
  /** Each seat's state and its waits, which its chip's mark lists. */
  seats: {
    label: string;
    state: RowState;
    pending: PendingKind | null;
    waits: AttentionRow[];
    href: string;
  }[];
  /**
   * When the project last moved: the newest `last_activity` across its seats
   * and the sessions its catalog remembers, or null when nothing has ever
   * written. It is the cell the row drew before the fleet - "3h" at a glance
   * - so a reader can see a project that has gone quiet without opening its
   * board.
   */
  lastActivity: WireTime | null;
  live: number;
  slots: number | null;
  queue: number;
  misses: MissRow[];
}

/**
 * How strong a state is beside its neighbours, so a row's own mark can be
 * the strongest among its seats: a failure outranks a question, a
 * question a run.
 */
const MARK_ORDER: string[] = [
  'failed',
  'needs',
  'auth',
  'unseen',
  'running',
  'spawning',
  'restarting',
  'idle',
  'asleep',
  'never',
];

/**
 * The fleet rows, from the snapshot and nothing else: the counts and the
 * misses are the server's own, and the mark is the strongest of the
 * project's seat marks - the same vocabulary a seat row draws, so the
 * fleet cannot invent a state the roster does not say.
 */
export function fleetRows(wire: HomeWire): FleetViewRow[] {
  return wire.fleet.map((row) => {
    const project = wire.projects.find(
      (entry) =>
        keyOf(entry.project.org, entry.project.name) ===
        keyOf(orgOf(wire, row.project), row.project),
    );
    const agents = wire.agents.filter(
      (agent) =>
        agent.slot.project === row.project &&
        (project === undefined || agent.slot.org === project.project.org),
    );
    const seats = agents.map((agent) => {
      const mine = row.attention.filter((wait) => wait.owner === agent.label);
      return {
        label: agent.label,
        state: stateOf(agent, wire.unseen),
        pending: agent.pending,
        waits: mine,
        href: hrefForSlot(agent.slot),
      };
    });
    // The newest write the project has: a live seat's, or a session the
    // catalog still remembers once no seat is left. **The catalog half is not
    // a nicety** - a seat exists only while a project holds a live session,
    // so a closed project is seatless, and reading the seats alone would word
    // `never` over a project that wrote ten minutes ago. Every project
    // without a resumed seat is in that state after a forge restart, because
    // only the seats that were left open come back on their own.
    const lastActivity = [
      ...agents.map((agent) => agent.last_activity),
      ...(project?.project.sessions.map((session) => session.last_activity) ?? []),
    ].reduce<WireTime | null>(
      (newest, at) =>
        at === null
          ? newest
          : newest === null || at.secs_since_epoch > newest.secs_since_epoch
            ? at
            : newest,
      null,
    );
    const strongest = seats.reduce<RowState>(
      (best, seat) =>
        MARK_ORDER.indexOf(markOf(seat.state).class) < MARK_ORDER.indexOf(markOf(best).class)
          ? seat.state
          : best,
      dormantState(lastActivity),
    );
    let restart: string | null = null;
    for (const agent of agents) {
      if (agent.lifecycle === 'Restarting' && agent.heal_attempt !== null) {
        restart = `${agent.label} ${restartLine(agent.heal_attempt, agent.heal_attempts)}`;
        break;
      }
    }
    const org = project?.project.org ?? orgOf(wire, row.project);
    // The lead is the row's own target; a project between lead sessions still
    // reads its slot, where the session page draws its start.
    const lead = seats.find((seat) => seat.label === 'lead');
    return {
      org,
      name: row.project,
      href: hrefFor({ name: 'board', org, project: row.project }),
      leadHref: lead?.href ?? hrefForSlot({ org, project: row.project, label: 'lead' }),
      state: strongest,
      waits: row.attention,
      restart,
      place: project === undefined ? { branch: null, files: null } : placeOf(project.work),
      gate: project === undefined ? null : gateLine(project.work.gate),
      seats,
      lastActivity,
      live: row.live_workers,
      slots: row.slots,
      queue: row.queue,
      // A project that cannot start says so on its own row: the refusal
      // the row drew before the fleet, kept as a miss rather than dropped.
      misses: [
        ...row.misses,
        ...(project === undefined
          ? []
          : (() => {
              const why = refusal(project.project.has_model, project.would_bind);
              return why === null ? [] : [{ kind: 'unknown' as const, label: why }];
            })()),
      ],
    };
  });
}

/**
 * One heading of the home's fleet: the rail's three states over project rows.
 *
 * The count is what the heading holds. A group the fleet has nothing for is
 * dropped rather than drawn empty, so the page opens on the sections that
 * exist.
 */
export interface FleetGroup {
  heading: string;
  klass: string;
  count: number;
  /** The strongest row's dot class, for a folded heading's `GroupFold`. */
  mark: string | null;
  rows: FleetViewRow[];
}

/** The three sections, in reading order; the rail and the home share them. */
export const GROUP_HEADINGS = ['needs you', 'working', 'asleep'] as const;

/** The heading's class for a rank: the attention section carries the warn tone. */
export const groupClassOf = (rank: number): string => (rank === 0 ? 'state needs' : 'state');

/**
 * The fleet grouped the way the rail groups its projects: the same three
 * states, read from the same `rankOf`, so a project reads in the same section
 * on either surface.
 *
 * A row ranks by its strongest seat - an ask outranks a run, a run outranks a
 * sleep - and a project with no live seat ranks asleep, which is what the
 * home's flat list could not say. **A wait on the person is not part of the rank**:
 * a task wait is often future work and its seat can be asleep, so the mark
 * and its list stay on the row while the group stays the seats' own (the maintainer,
 * 2026-11-03).
 */
export function fleetGroups(rows: FleetViewRow[]): FleetGroup[] {
  const groups: FleetGroup[] = GROUP_HEADINGS.map((heading, rank) => ({
    heading,
    klass: groupClassOf(rank),
    count: 0,
    mark: null,
    rows: [],
  }));
  for (const row of rows) {
    const rank = row.seats.reduce(
      (best, seat) => Math.min(best, rankOf(seat.state, seat.pending)),
      2,
    );
    const group = groups[rank];
    if (group === undefined) continue;
    group.rows.push(row);
    group.count += 1;
  }
  // Only the asleep section folds, and it is the last heading. Its rows can
  // only rank at a sleep, so the strongest one's dot is a shape the global
  // vocabulary styles; the two open sections draw no mark at all.
  const folded = groups[GROUP_HEADINGS.length - 1];
  if (folded !== undefined) {
    const strongest = folded.rows.reduce<{ class: string; dot: string } | null>((best, row) => {
      const mark = markOf(row.state);
      return best === null || MARK_ORDER.indexOf(mark.class) < MARK_ORDER.indexOf(best.class)
        ? mark
        : best;
    }, null);
    folded.mark = strongest?.dot ?? null;
  }
  return groups.filter((group) => group.rows.length > 0);
}

/** The org a project row belongs to, from the projects list. */
export function orgOf(wire: HomeWire, project: string): string {
  return wire.projects.find((entry) => entry.project.name === project)?.project.org ?? '';
}

/**
 * The state a row draws from what the snapshot carries.
 *
 * Five promotions the core does not make, all about what the mark means: a
 * backgrounded task is work even after the turn that started it settled, a
 * turn that finished while this view was not showing the seat answers "what
 * changed while I was away", a failed turn the view has not been shown
 * since is the one state the reader has to act on, a session that ENDED
 * rides its own mark until the seat is shown, and an ASK is the state's own
 * name whether or not the CLI's lifecycle has caught up - the view this
 * client replaced drew its triangle from the prompt queue rather than from a
 * lifecycle it had to trust. None is computed here - `has_background_work`,
 * `unseen`, `failed_turn`, `died` and `pending` all cross on the snapshot.
 */
export function stateOf(row: AgentRow, unseen: SessionSlot[]): RowState {
  // **A heal in progress outranks the death it is healing.** The death stays
  // on the row until the seat is shown, but a seat forge is actively bringing
  // back draws as working: the mark says it is coming back and the line says
  // which attempt, where a death's mark would send the reader to a failure
  // nothing is waiting on them for. The trade is that the death's reason is
  // not the row's line while an attempt is scheduled; it returns with the
  // seat's failure if the heal gives up.
  // **A heal in progress outranks the death it is healing.** The death stays
  // on the row until the seat is shown, but a seat forge is actively bringing
  // back draws as working: the mark says it is coming back and the line says
  // which attempt, where a death's mark would send the reader to a failure
  // nothing is waiting on them for. The trade is that the death's reason is
  // not the row's line while an attempt is scheduled; it returns with the
  // seat's failure if the heal gives up.
  if (row.lifecycle === 'Restarting') return { kind: 'lifecycle', lifecycle: 'Restarting' };
  // **A death outranks a failed turn**, both drawing the one failure mark:
  // the session ended, which is the larger fact about the seat.
  if (row.died) return { kind: 'died' };
  // The failure outranks every other promotion, and the view this client
  // replaced ordered it over the spinner and the diamond both.
  if (row.failed_turn !== null) return { kind: 'failed-turn' };
  // **A pending ask outranks work.** The seat is waiting on a person, which
  // is what needs-you means; the rank the rail groups by already reads it
  // this way, and a mark read from the lifecycle alone drew idle on a seat
  // whose ask was up (#1885).
  if (row.pending !== null) return { kind: 'lifecycle', lifecycle: 'Attention' };
  if (row.lifecycle === 'Idle' && row.has_background_work) {
    return { kind: 'lifecycle', lifecycle: 'Running' };
  }
  if (row.lifecycle === 'Idle' && unseen.some((slot) => sameSlot(slot, row.slot))) {
    return { kind: 'unseen' };
  }
  return { kind: 'lifecycle', lifecycle: row.lifecycle };
}

/** Two slots are the same seat; the session id is the occupant, not the address. */
function sameSlot(a: SessionSlot, b: SessionSlot): boolean {
  return a.org === b.org && a.project === b.project && a.label === b.label;
}

/**
 * Every mark one state draws, in each surface's own vocabulary.
 *
 * **One decision tree, two spellings.** The home row takes a class and a dot
 * shape; the rail takes a dot class. Those vocabularies differ, so the class
 * lists do - the mapping from state to meaning must not, and a second switch
 * is how the two came to disagree once already.
 */
export interface SeatMark {
  /** The home row's class. */
  class: string;
  /** The dot shape the home row's mark draws. */
  dot: string;
  /** The rail row's dot class. */
  rail: string;
}

const mark = (cls: string, dot: string, rail: string): SeatMark => ({
  class: cls,
  dot,
  rail,
});

/** The mark a state draws: one class and one dot shape per meaning. */
export function seatMark(state: RowState): SeatMark {
  if (state.kind === 'unseen') return mark('unseen', 'ok', 'unseen');
  // The failed turn and the death draw the same mark a failed session does:
  // one failure vocabulary, and the seat's own page tells the three apart.
  if (state.kind === 'failed-turn' || state.kind === 'died') {
    return mark('failed', 'bad', 'failed');
  }
  if (state.kind === 'never-started') return mark('never', 'off', 'off');
  switch (state.lifecycle) {
    case 'Running':
      return mark('running', 'live', 'live');
    case 'Spawning':
      return mark('spawning', 'live', 'live');
    // A seat between heal attempts is work in flight, not a person's to
    // act on: forge is bringing it back by itself, and the row says which
    // attempt is next.
    case 'Restarting':
      return mark('restarting', 'restarting', 'restarting');
    case 'Idle':
      return mark('idle', 'live', 'idle');
    case 'Attention':
      return mark('needs', 'warn', 'needs');
    // Sign-in needed is a failure a person has to act on, and neither the
    // rail nor the header has an auth shape of its own.
    case 'AuthRequired':
      return mark('auth', 'bad', 'failed');
    case 'Failed':
      return mark('failed', 'bad', 'failed');
    // Both are a session that is not there: the subprocess is gone, or
    // `/logout` took it. One mark, because the row says the same thing.
    case 'Sleeping':
    case 'LoggedOut':
      return mark('asleep', 'off', 'off');
  }
}

/** The home row's class and dot for a state. */
export function markOf(state: RowState): { class: string; dot: string } {
  const { class: cls, dot } = seatMark(state);
  return { class: cls, dot };
}

/**
 * What a needs-you row says the seat is waiting on.
 *
 * **A record, not a chain of ternaries**: a new wire kind is a compile error
 * until it has words of its own, the same guard the server's `PendingAsk`
 * match is. The fallback a chain ends with is exactly how a terminal
 * hand-off came to read as a permission prompt.
 */
export const PENDING_WORDS: Record<PendingKind, string> = {
  question: 'asked you a question',
  permission: 'a permission prompt is waiting',
  slack_draft: 'a Slack draft is waiting',
  browser_hand_off: 'the browser hand-off is waiting',
  terminal_hand_off: 'a terminal hand-off is waiting',
  document_hand_off: 'a document hand-off is waiting',
  settings_write: 'a settings write is waiting',
  vault: 'a vault call is waiting',
};

/**
 * Where a row sits in the rail or the home's fleet. The three groups are also
 * the order they read in, so the rank is the order and the array index both.
 *
 * Shared by both surfaces because the grouping must not diverge: the home's
 * headings and the rail's sections are the same three states, and a rank
 * computed twice would drift the first time one of them grew a state.
 *
 * **Needs-you is the states that need a person NOW**: a pending ask, a failed
 * turn or a death the reader has not been shown, and the lifecycles
 * Attention, Failed and AuthRequired. A wait on the person is not one of them - it
 * is a mark on the row, and a task wait is often future work whose seat can
 * be asleep.
 */
export function rankOf(state: RowState, pending: PendingKind | null): number {
  // An ask outranks the lifecycle: a session holds a prompt while the core
  // still calls it idle, and what it is waiting on is a person.
  if (pending !== null) return 0;
  if (state.kind === 'unseen') return 1;
  // A failed turn is the seat's own version of a needed person, so it ranks
  // with the attention states rather than with the completions - and so does
  // a death the reader has not been shown.
  if (state.kind === 'failed-turn' || state.kind === 'died') return 0;
  if (state.kind === 'never-started') return 2;
  switch (state.lifecycle) {
    case 'Attention':
    case 'Failed':
    case 'AuthRequired':
      return 0;
    case 'Sleeping':
    case 'LoggedOut':
      return 2;
    default:
      return 1;
  }
}

/** The task-status chip. */
export function chipFor(status: string): string {
  switch (status) {
    case 'in_progress':
      return 'in progress';
    case 'completed':
      return 'done';
    default:
      return status.replace('_', ' ');
  }
}

/**
 * What the artifact column shows: one short token, not the whole thing.
 *
 * A task's artifact is a PR URL or a path, and either would push the row's
 * other cells off a narrow screen, so a PR URL reads `PR 148` and a path
 * reads its file name.
 */
export function artifactLabel(artifact: string): string {
  const trimmed = artifact.replace(/\/+$/, '');
  const parts = trimmed.split('/');
  const last = parts.pop() ?? '';
  const kind = parts.pop() ?? '';
  if (last !== '' && (kind === 'pull' || kind === 'issues')) {
    return `${kind === 'pull' ? 'PR ' : '#'}${last}`;
  }
  return last === '' ? trimmed : last;
}

/**
 * The artifact as a target a browser can follow, or `null` when it is not
 * one: only a whole absolute URL is, since an anchor built from a path or a
 * sentence addresses a relative URL that does not exist.
 */
export function followable(artifact: string): string | null {
  const trimmed = artifact.trim();
  if (/\s/.test(trimmed)) return null;
  const match = /^(https?):\/\/([^/?#]+)/i.exec(trimmed);
  if (!match) return null;
  return (match[2] ?? '') === '' ? null : trimmed;
}

/**
 * The five states that cross as a bare string, as the card's detail words
 * them. A `Record` over the union rather than a `switch`, so a state the
 * core adds is a compile error here and no string ever reaches an `in`.
 */
const MODEL_STATE_WORDS: Record<Extract<DictateModelState, string>, string> = {
  pending: 'waiting',
  verifying: 'verifying',
  fetched: 'fetched',
  loading: 'loading',
  ready: 'loaded',
};

/**
 * One model's state as the card's detail line words it.
 *
 * The lookup's `?? 'failed'` is the total function, not a fallback path:
 * `homeFrom` has already turned a state outside the five into `pending`, so
 * the only way to reach it is a boundary that stopped narrowing - and a card
 * that reads `failed` says so, where a missing entry would draw a blank.
 */
export function modelState(state: DictateModelState): string {
  if (typeof state !== 'string') return 'downloading' in state ? 'fetching' : 'failed';
  return MODEL_STATE_WORDS[state] ?? 'failed';
}

/** Why preflight stopped, in the two words the card has room for. */
export function failureKind(failure: DictateFailure): string {
  return 'hash_mismatch' in failure ? 'hash mismatch' : 'failed';
}

/**
 * The file a failure names, which a hash mismatch is the reason for: the
 * card says which bytes are wrong rather than that something went wrong.
 */
export function failureFile(failure: DictateFailure): string {
  if ('hash_mismatch' in failure) {
    const parts = failure.hash_mismatch.path.replace(/\/+$/, '').split('/');
    return parts[parts.length - 1] ?? failure.hash_mismatch.path;
  }
  if ('cancelled' in failure) return 'stopped';
  return failure.other.message;
}

/** `MAJOR.MINOR.PATCH`, ignoring a `-pre.1` or `+build` suffix on the patch. */
function parseSemverTriple(value: string): [number, number, number] | null {
  const [majorText, minorText, patchText] = value.split('.');
  if (majorText === undefined || minorText === undefined || patchText === undefined) return null;
  const major = Number.parseInt(majorText, 10);
  const minor = Number.parseInt(minorText, 10);
  let digits = '';
  for (const char of patchText) {
    if (char < '0' || char > '9') break;
    digits += char;
  }
  const patch = Number.parseInt(digits, 10);
  if (!Number.isInteger(major) || !Number.isInteger(minor) || !Number.isInteger(patch)) return null;
  return [major, minor, patch];
}

function isStrictlyNewer(lhs: string, rhs: string): boolean {
  const a = parseSemverTriple(lhs);
  const b = parseSemverTriple(rhs);
  if (a === null || b === null) return false;
  const [aMajor, aMinor, aPatch] = a;
  const [bMajor, bMinor, bPatch] = b;
  if (aMajor !== bMajor) return aMajor > bMajor;
  if (aMinor !== bMinor) return aMinor > bMinor;
  return aPatch > bPatch;
}

/**
 * The published version to name, when npm has a newer one than the installed
 * CLI. Both sides are required, so a probe that resolved only one names
 * nothing rather than claiming an update it cannot see.
 */
export function availableVersion(installed: string | null, latest: string | null): string | null {
  if (installed === null || latest === null) return null;
  return isStrictlyNewer(latest, installed) ? latest : null;
}

/** How long ago `at` was, in the shortest unit that reads. */
export function elapsedLabel(at: WireTime, now: number): string {
  const seconds = Math.max(0, Math.floor(now / 1000) - at.secs_since_epoch);
  if (seconds < 60) return 'now';
  if (seconds < 3600) return `${Math.floor(seconds / 60)}m`;
  if (seconds < 86400) return `${Math.floor(seconds / 3600)}h`;
  return `${Math.floor(seconds / 86400)}d`;
}

/**
 * What a row's age cell reads as, before a clock is applied to it.
 *
 * **The row carries its age as data, not as a rendered string.** A page's
 * clock moves every 30 s, and a string built here would be rebuilt with it -
 * re-deriving every row on the seat. A raw stamp lets the cell read the
 * clock itself, so only the text that changes re-renders.
 */
export type AgeReading = WireTime | 'never' | 'now';

/** The clock's own reading of an `AgeReading`, for a cell that draws it. */
export function ageLabel(at: AgeReading, now: number): string {
  return typeof at === 'string' ? at : elapsedLabel(at, now);
}

/**
 * How long ago the session last wrote, as the raw stamp an age cell reads
 * against its clock. A project nothing has run in is `never`; a live session
 * with no transcript yet has only just started, which is `now` rather than an
 * absence.
 */
export function whenOf(row: Row): AgeReading {
  if (row.state.kind === 'never-started') return 'never';
  if (row.lastActivity === null) return 'now';
  return row.lastActivity;
}

/**
 * The same cell for a fleet row, which reads its witnesses rather than a
 * state: a project holds no seats the moment its sessions close, so the mark
 * comes from the same dormant decision and the age from the same catalog -
 * `never` only where neither a seat nor a session is behind the row.
 *
 * `never` is that row; `now` is a live seat that has not written yet.
 */
export function ageOf(row: Pick<FleetViewRow, 'lastActivity' | 'seats'>, now: number): string {
  if (row.lastActivity !== null) return elapsedLabel(row.lastActivity, now);
  return row.seats.length > 0 ? 'now' : 'never';
}

/** The band's own cards, each quiet until its own state says otherwise. */
function band(wire: HomeWire, address: string): BandCard[] {
  const gateway = wire.accounts.gateway;
  const gatewayCard: BandCard = gateway.bind_error
    ? {
        title: 'gateway',
        tone: 'bad',
        value: `failed :${gateway.port}`,
        detail: gateway.bind_error,
        href: null,
      }
    : gateway.ready
      ? {
          title: 'gateway',
          tone: 'ready',
          value: `bound :${gateway.port}`,
          detail: 'inference listener',
          href: null,
        }
      : {
          title: 'gateway',
          tone: 'warn',
          value: 'binding',
          detail: 'inference listener',
          href: null,
        };

  const models = wire.dictate.snapshot.models;
  const failure = wire.dictate.snapshot.failure;
  // A card that is a way in. It stays a door with dictation off, too:
  // the models page draws the off state and names the key that would switch
  // it on, which is where a reader who came looking for dictation lands.
  const door = '/models';
  const dictation: BandCard =
    models.length === 0
      ? { title: 'dictation', tone: 'off', value: 'off', detail: 'enabled = false', href: door }
      : failure !== null
        ? {
            title: 'dictation',
            tone: 'bad',
            value: failureKind(failure),
            detail: failureFile(failure),
            href: door,
          }
        : (() => {
            const ready = models.filter((model) => model.state === 'ready').length;
            return {
              title: 'dictation',
              tone: ready === models.length ? 'ready' : 'warn',
              value: `${ready} of ${models.length} loaded`,
              detail: models.map((model) => modelState(model.state)).join(', '),
              href: door,
            };
          })();

  const ready = wire.accounts.loading.filter((row) => row.state === 'ready').length;
  const bailed = wire.accounts.loading.filter((row) => row.state === 'bailed').length;
  const value = bailed === 0 ? `${ready} ready` : `${ready} ready \u{b7} ${bailed} bailed`;
  // `all_loaded` is the pool having settled AND the listener having bound, so
  // false is not the same as work in progress: with a bind error the card
  // would read "probing" for ever beside a gateway card already saying the
  // address is in use. The view this client replaced named the failure, and
  // this takes its shape. No accounts declared is the third case, where
  // `all_loaded` is vacuously true and a green `0 ready` would claim a pool
  // that is not there.
  const accounts: BandCard =
    gateway.bind_error !== null
      ? { title: 'accounts', tone: 'bad', value, detail: gateway.bind_error, href: null }
      : wire.accounts.loading.length === 0
        ? {
            title: 'accounts',
            tone: 'off',
            value: 'none',
            detail: 'no accounts declared',
            href: null,
          }
        : {
            title: 'accounts',
            tone: bailed > 0 ? 'bad' : wire.accounts.all_loaded ? 'ready' : 'warn',
            value,
            detail: wire.accounts.all_loaded ? 'probed' : 'probing',
            href: null,
          };

  // The address is the client's own: it connected to this forge, so it is
  // the read of where this page is served from. Drawn as `host:port` rather
  // than the socket URL it is held as, which is what a reader recognises.
  //
  // **The server card is a way in**, with dictation, extensions and
  // settings: the whole card opens the connect screen, so pointing the
  // client at another forge - a scratch stack, a second machine - needs no relaunch
  // (the maintainer, 2026-10-12: "rename that web to server... make that entire box
  // clickable, just like how Dictation and Extensions are").
  return [
    gatewayCard,
    {
      title: 'server',
      tone: 'ready',
      value: displayAddress(address),
      detail: 'connect elsewhere',
      href: hrefFor({ name: 'connect' }),
    },
    dictation,
    accounts,
  ];
}

/**
 * The extensions card: the band card the home appends, and a way in.
 *
 * It reads the `extensions` subject rather than the home snapshot, because
 * what a reader wants here - how many plugins are installed and whether any
 * is behind its marketplace - is in that read and nowhere on the wire the
 * home carries. `read` is `null` until that read lands (and forever, on a
 * page rendered without a connection), which is its own state rather than a
 * zero.
 */
export function extensionsCard(read: ExtensionsRead | null, refused = false): BandCard {
  const door = hrefFor({ name: 'extensions' });
  if (read === null) {
    return {
      title: 'extensions',
      tone: 'off',
      value: refused ? 'unread' : 'reading',
      detail: refused ? 'open to see why' : 'plugins · marketplaces',
      href: door,
    };
  }
  if (read.snapshot === null) {
    return {
      title: 'extensions',
      tone: 'bad',
      value: 'unread',
      detail: 'no plugins root resolves',
      href: door,
    };
  }
  const counts = railCounts(read);
  const stale = stalePlugins(read).length;
  return {
    title: 'extensions',
    tone: stale > 0 ? 'warn' : 'ready',
    value: `${counts.installed} plugin${counts.installed === 1 ? '' : 's'}`,
    detail:
      stale > 0
        ? `${stale} update${stale === 1 ? '' : 's'} waiting`
        : `${counts.marketplaces} marketplace${counts.marketplaces === 1 ? '' : 's'}`,
    href: door,
  };
}

/**
 * The settings card: the band card the home appends beside extensions, and
 * a way in. The page reads its own document from the socket, so the card
 * carries no state of the home's - it names what the page is.
 */
export function settingsCard(): BandCard {
  return {
    title: 'settings',
    tone: 'ready',
    value: 'read-only',
    detail: 'the effective config',
    href: hrefFor({ name: 'settings' }),
  };
}

/** The key a project and the seats that belong to it are matched by. */
function keyOf(org: string, name: string): string {
  return `${org}\u0000${name}`;
}

/**
 * Why a spawn here would be refused, or `null` when it would not be: the
 * two the row cannot run for, told apart by what the wire carries.
 */
export function refusal(hasModel: boolean, wouldBind: boolean): string | null {
  if (!hasModel) return 'no model declared - add `model` to this project';
  if (!wouldBind) return 'no usable accounts';
  return null;
}

/** The lowest millisecond value a row's time carries, for a max over times. */
function toMillis(at: WireTime | null): number | null {
  return at === null ? null : at.secs_since_epoch * 1000 + Math.floor(at.nanos_since_epoch / 1e6);
}

/**
 * The `where` cell's two parts, kept apart because the sheet weights them
 * apart. A count of zero is not a fact about the tree, so it draws nothing.
 *
 * Exported because the session page's own git section draws the same two
 * parts as one line, and a second rule for the same cell is how two surfaces
 * start describing one tree differently.
 */
export function placeOf(work: WorkState): Row['place'] {
  const changed = work.changed;
  const files =
    changed === null || changed === 0 ? null : changed === 1 ? '1 file' : `${changed} files`;
  return { branch: work.branch, files };
}

/** What a row says when its working directory is not there to read. */
export function gateLine(gate: Gate): string | null {
  switch (gate) {
    case 'in_repo':
      return null;
    case 'not_a_repository':
      return 'not a git repository, so there is no branch to show';
    case 'gone':
      return 'its working directory is not there';
    case 'scanner_failed':
      return 'its working tree could not be read';
  }
}

/** How close to done a task is, in-progress first. */
function statusRank(status: TaskStatus): number {
  switch (status) {
    case 'in_progress':
      return 0;
    case 'waiting':
      return 1;
    case 'pending':
      return 2;
    case 'completed':
      return 3;
    case 'failed':
      return 4;
    case 'canceled':
      return 5;
  }
}

/** The artifact a row's cell shows: the first PR or path link, label first. */
function firstArtifact(task: Task): string | null {
  const link = task.links.find((entry) => entry.kind === 'pr' || entry.kind === 'path');
  if (link === undefined) return null;
  return link.label ?? link.target;
}

/**
 * The task a row shows: the one this label holds that is furthest from done.
 *
 * Picking by position instead would show whatever the store happened to
 * return first, which is insertion order within a run and key order across a
 * restart: a label reused by a new worker can hold the last occupant's
 * finished task, and the row would show it under a state column saying
 * running.
 */
function taskFor(tasks: Task[], label: string): Task | null {
  const held = tasks.filter((task) => task.owner !== null && task.owner.label === label);
  if (held.length === 0) return null;
  return held.reduce((best, task) =>
    statusRank(task.status) < statusRank(best.status) ? task : best,
  );
}

/**
 * One agent's row, from the snapshot and nothing else.
 *
 * `place` and `gate` come from the SEAT's own `work` and never the project's:
 * `ProjectWire.work` is one read built from the lead's seat, so drawing it on
 * a worker's row puts the project's branch under the worker's name - and
 * `main` there reads as the worker's branch rather than as something missing.
 * `null` is a seat forge holds no directory for, which draws the blank rather
 * than borrowing a tree it is not in.
 */
function rowOf(
  agent: AgentRow,
  name: string,
  rows: BoardRow[],
  unseen: SessionSlot[],
  waits: AttentionRow[],
): Row {
  const held = taskFor(
    rows.map((entry) => entry.task),
    agent.label,
  );
  const mine = waits.filter((wait) => wait.owner === agent.label);
  return {
    slot: agent.slot,
    state: stateOf(agent, unseen),
    name,
    place: agent.work === null ? { branch: null, files: null } : placeOf(agent.work),
    tree: agent.tree,
    gate: agent.work === null ? null : gateLine(agent.work.gate),
    task:
      held === null
        ? null
        : {
            subject: held.subject,
            chip: chipFor(held.status),
            artifact: firstArtifact(held),
          },
    pending: agent.pending,
    waits: mine,
    reason: agent.reason,
    heal:
      agent.lifecycle === 'Restarting' && agent.heal_attempt !== null
        ? { attempt: agent.heal_attempt, attempts: agent.heal_attempts }
        : null,
    lastActivity: agent.last_activity,
    failedTurn: agent.failed_turn,
    engine: agent.engine,
  };
}

/**
 * The state a project with no seat draws: asleep once anything ever ran,
 * never-started only when nothing did.
 *
 * **One decision for both surfaces.** The rail's dormant row and the home's
 * fleet seed read the same history, so a project cannot read `never` on the
 * home while the rail calls it Sleeping.
 */
function dormantState(lastRan: WireTime | null): RowState {
  return lastRan === null
    ? { kind: 'never-started' }
    : { kind: 'lifecycle', lifecycle: 'Sleeping' };
}

/**
 * The row a project nobody has started gets.
 *
 * The project's own read is the right one here and nowhere else: there is no
 * seat to read a tree for, and the cell is filled for a project that has
 * never run, which is the whole point of the project's own `work`.
 */
function dormantRow(wire: ProjectWire, lastRan: WireTime | null, waits: AttentionRow[]): Row {
  const mine = waits.filter((wait) => wait.owner === 'lead');
  return {
    slot: { org: wire.project.org, project: wire.project.name, label: 'lead' },
    state: dormantState(lastRan),
    name: wire.project.name,
    place: placeOf(wire.work),
    tree: null,
    gate: gateLine(wire.work.gate),
    task: null,
    pending: null,
    waits: mine,
    reason: null,
    heal: null,
    lastActivity: lastRan,
    failedTurn: null,
    engine: null,
  };
}

/**
 * A restarting seat in words: the attempt forge is on, and the cap when the
 * server named one, so the row reads `restarting (1 of 3)`.
 */
export function restartLine(attempt: number, attempts: number | null): string {
  return attempts === null
    ? `restarting (attempt ${attempt})`
    : `restarting (${attempt} of ${attempts})`;
}

/**
 * One project's rows: its lead, and its workers under it.
 *
 * Exported because the session page's rail draws the same rows. The rail
 * groups the projects by the strongest state among their rows and keeps them
 * in `forge.toml`'s order, which is the roster's order rather than the org
 * grouping the home sorts into - so the rail cannot read them off `homeView`.
 *
 * `board` is the project's own rows, from the board's subject (#2517): the
 * home no longer carries them, and a rail that passes `null` (a landing that
 * only needs the order) draws its rows without a task cell.
 */
export function projectRows(
  wire: HomeWire,
  row: ProjectWire,
  board: BoardWire | null = null,
): ProjectRows {
  const boardRow = board?.projects.find(
    (entry) =>
      keyOf(entry.project.org, entry.project.name) === keyOf(row.project.org, row.project.name),
  );
  const rows = boardRow?.rows ?? [];
  const project = row.project;
  const seats = wire.agents.filter(
    (agent) => keyOf(agent.slot.org, agent.slot.project) === keyOf(project.org, project.name),
  );
  const lastRan = project.sessions.reduce<WireTime | null>(
    (latest, session) =>
      toMillis(session.last_activity) !== null &&
      (latest === null || (toMillis(session.last_activity) ?? 0) > (toMillis(latest) ?? 0))
        ? session.last_activity
        : latest,
    null,
  );

  // A project's row is its lead, and both pages name it for the project: the
  // lead's label is its identity, not what the row is called here.
  const waits = wire.fleet.find((fleet) => fleet.project === project.name)?.attention ?? [];
  const [head, ...rest] = seats;
  const lead =
    head === undefined
      ? dormantRow(row, lastRan, waits)
      : rowOf(head, project.name, rows, wire.unseen, waits);
  // Every started row draws its own seat's tree, which is the read the ROW
  // carries: the project's `work` is the lead's seat whatever row it lands on.
  const workers = rest.map((agent) => rowOf(agent, agent.label, rows, wire.unseen, waits));
  return { lead, workers, started: head !== undefined, waits };
}

/** Read the snapshot into the shape the markup wants. */
export function homeView(wire: HomeWire, address: string): HomeView {
  const fleetRefused = wire.fleet_refused ?? null;
  return {
    upstream: wire.service_status,
    fleet: fleetRows(wire),
    fleetRefused,
    header: {
      // A failed seat is not up: a crashed lead keeps its roster row until
      // a reader is shown it, and counting it would name an agent that is
      // not running.
      liveAgents: wire.agents.filter((agent) => agent.lifecycle !== 'Failed').length,
      tasks: fleetRefused === null ? wire.fleet.reduce((total, row) => total + row.rows, 0) : null,
      projects: wire.projects.length,
      installed: wire.cli_version?.installed ?? null,
      update: availableVersion(
        wire.cli_version?.installed ?? null,
        wire.cli_version?.latest ?? null,
      ),
      version: wire.forge_version_short,
    },
    band: band(wire, address),
  };
}
