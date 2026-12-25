/**
 * The home's snapshot, as `crates/forge-server/src/transport/wire.rs` writes
 * it, typed against the server's own fixture beside this file.
 *
 * The board's own detail - each project's rows, schedules and connector sets -
 * is `wire/board.ts`'s since #2517: the home is the fleet glance, and a board
 * read is its own subject. The row narrowing here is shared with that file.
 */

import { sameSlot, slotOf, type SessionUpdate } from '../protocol';
import { reportFrom, type ServiceReport } from './fleet';
import {
  lifecycleOriginFrom,
  promptStateFrom,
  type LifecycleOrigin,
  type PromptState,
} from './lifecycle';
import { bind, stable } from './stable';
import {
  modelStateFrom,
  narrow,
  type DictateFailure,
  type DictateModelState,
  type EngineName,
  type SessionSlot,
} from './types';

/** `SessionLifecycleState`, as the core's own enum serialises. */
export type Lifecycle =
  | 'Sleeping'
  | 'Spawning'
  | 'Idle'
  | 'Running'
  | 'Attention'
  | 'AuthRequired'
  | 'Failed'
  | 'Restarting'
  | 'LoggedOut';

/** `PendingInteractionKind`: the asks a row can name, one kind per ask
 *  source - the two prompts a session holds, and the drafts, hand-offs,
 *  configuration writes and vault calls parked in the workspace's own
 *  registries. */
export type PendingKind =
  | 'question'
  | 'permission'
  | 'slack_draft'
  | 'browser_hand_off'
  | 'terminal_hand_off'
  | 'document_hand_off'
  | 'settings_write'
  | 'vault';

/** `forge_gateway::LoadingState`, as the account pool reports it. */
type LoadingState = 'loading' | 'ready' | 'bailed';

/** `forge_server::work::Gate`: what git said about a row's tree. */
export type Gate = 'in_repo' | 'not_a_repository' | 'gone' | 'scanner_failed';

/** A `SystemTime`, which serde writes as a pair rather than a number. */
export interface WireTime {
  secs_since_epoch: number;
  nanos_since_epoch: number;
}

/** The branch a tree is on, how much moved in it, and whether git ran. */
export interface WorkState {
  branch: string | null;
  changed: number | null;
  gate: Gate;
}

/** A task's status. */
export type TaskStatus =
  'pending' | 'in_progress' | 'waiting' | 'completed' | 'failed' | 'canceled';

/** The default that runs when an ask is ignored past its deadline. */
type DefaultIfIgnored = 'escalate' | 'expire' | 'reask';

/** A wait's deadline and the named default it runs. */
interface DeadlineWire {
  at: WireTime;
  default: DefaultIfIgnored;
}

/** How long the person's own deferral lasts. */
type SnoozeUntilWire = { at: WireTime } | 'activity';

interface SnoozeWire {
  until: SnoozeUntilWire;
  since: WireTime;
}

/** Why a row cannot proceed, when it is waiting. */
interface WaitingWire {
  /**
   * `null` for a row migrated from the old `blocked` spelling, and for a
   * kind this client is older than - both draw the plain `waiting` chip.
   */
  kind: 'user' | 'dependency' | 'resource' | 'orchestrator' | null;
  detail: string | null;
  /**
   * An orchestrator wait's ask in one sentence. Null for the hand-over
   * shape, a questionless orchestrator wait held to the cut's merge or
   * close, whose words ride `detail`; null for every other kind too, whose
   * words ride `detail` (and, for an ask on the person, `request`).
   */
  question?: string | null;
  /**
   * The tasks it waits on, for a dependency: one or more ids, sorted and
   * deduplicated at write. Empty for every other wait kind written since the
   * blocker-set shape and for a legacy dependency wait stored with no
   * blocker; a pre-cut non-dependency record may still carry one, which
   * `blocks` and the board ignore.
   */
  on: string[];
  /** The verify gate: the board's action is approve / send back. */
  verification: boolean;
  /** The orchestrator parked the wait by design: the chase leaves it alone. */
  parked?: boolean;
  /** When the wait began; absent on a row stored before the field existed. */
  since?: WireTime | null;
  /** When the orchestrator last re-raised the wait; absent on an older server. */
  raised_at?: WireTime | null;
  /** The deadline that runs its named default if the ask is ignored. */
  due?: DeadlineWire | null;
  /** When the person marked it seen without answering it. */
  acknowledged_at?: WireTime | null;
  /** The person's own deferral, until a time or the row's next move. */
  snoozed?: SnoozeWire | null;
}

/** What a link points at. Generic to any VCS. */
type LinkKind = 'spec' | 'plan' | 'issue' | 'pr' | 'branch' | 'path' | 'other';

/** One reference a row carries. */
export interface TaskLinkWire {
  kind: LinkKind;
  label: string | null;
  target: string;
}

/** What an ask on the person needs back. */
type AskKind = 'decision' | 'clarification' | 'exception' | 'teaching';

/** An exception's disposal, enumerated so the door is the same everywhere. */
export type Disposition = 'retry' | 'rescope' | 'drop' | 'diagnose';

/** The ask on the person: its kind, question and options or class. A look
 *  carries none (it is the verification wait). */
interface RequestWire {
  /** Absent reads as a decision, the kind every pre-revision ask was. */
  kind?: AskKind;
  question: string;
  options: string[];
  class?: string | null;
}

/**
 * What a completion rests on: the excerpt a reader sees and the gate's own
 * verdict. `verified_at` absent is `unknown` - never success.
 */
interface EvidenceWire {
  /** The project orchestrator's own verification, in words, for an artifact
   *  the gate cannot check mechanically; drawn as the evidence line, with
   *  the excerpt kept behind the same `more`. */
  orchestrator_verified: string | null;
  excerpt: string | null;
  verified_at: WireTime | null;
  problem: string | null;
}

/**
 * One task. `description` and `last_fired`-style fields carry
 * `skip_serializing_if`, so a stored entry written before a field existed
 * arrives without it rather than as null.
 */
export interface Task {
  id: string;
  project_name: string;
  subject: string;
  active_form: string | null;
  /** The brief. The board's bulk read drops it; `tasks__get` returns it. */
  detail: string | null;
  status: TaskStatus;
  /** Finite work with a finish line, or standing work checked on a cadence. */
  kind: 'finite' | 'standing';
  owner: SessionSlot | null;
  parent: string | null;
  waiting_on: WaitingWire | null;
  /** The ask on the person. A look carries none. */
  request?: RequestWire | null;
  estimate: { words: string; secs: number } | null;
  /** A standing row's check interval. */
  cadence?: { words: string; secs: number } | null;
  rank: number | null;
  verify: 'user' | 'none' | null;
  /** An orchestrator's record of the look it completed on the user's behalf. */
  attested?: { evidence: string; at: WireTime } | null;
  /** The user reserved this row's pick: the sweep leaves it for them. */
  reserved?: 'user' | null;
  links: TaskLinkWire[];
  /** What the completion rests on, and the gate's own check of it. */
  evidence?: EvidenceWire | null;
  /** How many writes the row has taken; an update states the one it read. */
  version: number;
  archived_at: WireTime | null;
  created_at: WireTime;
  updated_at: WireTime;
}

/**
 * A `tasks_changed` update as its project and a digest of the tasks it
 * carries, for a store that skips a re-read when the set has not moved.
 *
 * **The chase sweep used to announce every project every 30 s with the set
 * unchanged** (#2540). A board that re-read 628 KB for that, or a home that
 * re-read its snapshot, was a loop with no news in it; the sweep no longer
 * sends them, and the skip stays because any re-announced set is still no
 * read.
 * The project comes from the update's key, so an empty set is comparable
 * too: the store's last digest tells an unchanged empty set from a deletion
 * that emptied the project.
 */
export function tasksChanged(update: SessionUpdate): { project: string; digest: string } | null {
  const payload = (
    update as {
      tasks_changed?: { key?: { project?: unknown }; tasks?: unknown };
    }
  ).tasks_changed;
  if (payload === undefined) return null;
  const tasks = payload.tasks;
  if (!Array.isArray(tasks)) return null;
  const named = (tasks[0] as { project_name?: unknown } | undefined)?.project_name;
  const project =
    typeof payload.key?.project === 'string'
      ? payload.key.project
      : typeof named === 'string'
        ? named
        : null;
  if (project === null || project === '') return null;
  return { project, digest: digestOf(tasks) };
}

/**
 * A short, stable digest of one project's task set. A hash rather than the
 * encoded set: 16 projects of exact JSON is ~315 KB held for the loop the
 * digest exists to stop.
 */
function digestOf(tasks: unknown[]): string {
  const text = JSON.stringify(tasks);
  let hash = 2166136261;
  for (let at = 0; at < text.length; at += 1) {
    hash ^= text.charCodeAt(at);
    hash = Math.imul(hash, 16777619);
  }
  return `${text.length}:${(hash >>> 0).toString(16)}`;
}

/**
 * What the board derives on one row, one boolean per fact. Computed on
 * the server from the history and session liveness - the client draws
 * them, never re-derives them.
 */
export interface Marks {
  /** Pending with nothing waiting on it and not reserved for the user. */
  ready: boolean;
  /** Has a pull-request link not known to be merged. */
  in_review: boolean;
  /** Worked time past the estimate, or a wait past its window. */
  overdue: boolean;
  /** Is anyone on this? No touch past the band, or a dead owner. */
  stale: boolean;
  /** Every child terminal, its retro run - an epic the orchestrator may close. */
  to_close: boolean;
}

/** One board row: the record plus what the board derived. */
export interface BoardRow {
  task: Task;
  worked_secs: number;
  updated_secs_ago: number;
  /**
   * Whether the owner has a session behind it. The `stale` mark folds this
   * in with the no-movement window; the window's provenance line reads it
   * alone, because a live owner who has not touched the row is stuck
   * rather than gone.
   */
  owner_live: boolean;
  /**
   * How long the current wait has run, measured by the server from the
   * wait's OWN start - never the row's last edit, which any touch moves.
   * `null` when the row is not waiting.
   */
  wait_secs: number | null;
  marks: Marks;
  /** A parent's children: how many are completed, of how many. */
  rollup: [number, number] | null;
  /** A child's parent subject. */
  parent_subject: string | null;
  /**
   * The ids of the live rows waiting directly on this row, sorted. Derived
   * on read; empty when none or on a payload older than the field.
   */
  blocks: string[];
  /**
   * The row's own transitions. **The board's bulk read no longer carries
   * them** - they load on demand (`tasks__get`) - so a frame-applied row
   * has none; a capture from before the trim may.
   */
  history: BoardTransition[];
  /** How many transitions the row has in all, never fewer than the list above. */
  history_total: number;
  /**
   * The acknowledgement stood unanswered past the drive's own threshold:
   * the person marked it seen and forgot it. Derived server-side from the
   * row's persisted acknowledgement; absent on an older payload, which
   * reads as not forgotten.
   */
  forgotten?: boolean;
  /**
   * The instant this row's carried figures were captured, ms since the epoch.
   *
   * **This client's landing of the row's own write, not the newest write of
   * any row.** A whole read anchors every row to itself, and a later patch
   * anchors only the rows it carried (the server sends just the rows that
   * moved, and leaves the clock fields to the page); a frame that introduces
   * a row anchors it to the frame. An untouched row keeps the instant it
   * last arrived with. The page's clock advances each row from its own
   * instant (`board/clock.ts`).
   */
  read_at?: number;
}

/**
 * The mover of one transition: a seat, the user, or the core's own
 * machinery (a cleared dependency, the verify gate, archiving). `unknown` is
 * this client's own case, narrowed where the field enters: a `by` a newer
 * server invents reads as an unknown mover rather than as a seat shape this
 * client would dereference into a crash.
 */
export type ByWire = { seat: SessionSlot } | 'user' | 'system' | 'unknown';

/** One status transition of a row, as the board's detail drawer reads it. */
interface BoardTransition {
  from: TaskStatus | null;
  to: TaskStatus;
  at: WireTime;
  by: ByWire;
}

/**
 * One named miss on a fleet row, narrowed once where it enters: the wire
 * sends `"stalled_queue"` or `{"unaccounted_thread": "label"}`, and a
 * shape this client is older than reads as `unknown` rather than being
 * dropped - a miss nobody can see is the failure this board exists to
 * end.
 */
export type MissRow =
  | { kind: 'stalled'; label: string }
  | { kind: 'no-row'; label: string; thread: string }
  | { kind: 'unknown'; label: string };

/** Narrow one raw miss value from the wire. */
export function missFrom(value: unknown): MissRow {
  if (value === 'stalled_queue') {
    return { kind: 'stalled', label: 'queue is stalling' };
  }
  if (typeof value === 'object' && value !== null && 'unaccounted_thread' in value) {
    const label = (value as { unaccounted_thread?: unknown }).unaccounted_thread;
    if (typeof label === 'string') {
      // The bare label rides too: the window's own line names the seat and
      // what to do about it, rather than re-reading the sentence.
      return { kind: 'no-row', label: `${label} holds no row`, thread: label };
    }
  }
  return { kind: 'unknown', label: 'a miss this client does not know' };
}

/**
 * One project as the fleet page draws it: the counts and the named
 * misses. The rows themselves ride the board's own subject (#2517); this is
 * the glance.
 */
export interface FleetRow {
  project: string;
  live_threads: number;
  /** The project's thread cap, resolved (override or default). */
  slots: number | null;
  /** Ready unowned rows. */
  queue: number;
  /** Rows waiting on the user's decision. */
  waiting_on_user: number;
  /** The waits themselves, so a mark can say what is being asked. */
  attention: AttentionRow[];
  /** Every row the project holds, which the home's header totals. */
  rows: number;
  misses: MissRow[];
}

/** One wait that is on the person, as the rail names it. */
export interface AttentionRow {
  /** The task's id: the wait's identity is the task plus `raised_at` when present, else `at`. */
  task: string;
  /** The seat that raised it, by its label (`orchestrator` for the project's
   *  own). */
  owner: string;
  subject: string;
  /** The ask's own words, verbatim. */
  words: string;
  at: WireTime;
  /** When the orchestrator last re-raised the wait; absent on an older server. */
  raised_at?: WireTime | null;
}

/** One wait narrowed where it enters; a caller that cannot read one drops that wait, not the read. */
export function attentionFrom(value: unknown): AttentionRow {
  const held = (typeof value === 'object' && value !== null ? value : {}) as Record<
    string,
    unknown
  >;
  const { task, owner, subject, words, at, raised_at } = held;
  if (
    typeof task !== 'string' ||
    typeof owner !== 'string' ||
    typeof subject !== 'string' ||
    typeof words !== 'string' ||
    typeof at !== 'object' ||
    at === null
  ) {
    throw new Error('a decision wait this page cannot read');
  }
  // The age is drawn off both numbers: an object without them is no time,
  // and a NaN would draw as `NaNd` rather than as unreadable.
  const { secs_since_epoch, nanos_since_epoch } = at as Record<string, unknown>;
  if (
    typeof secs_since_epoch !== 'number' ||
    !Number.isInteger(secs_since_epoch) ||
    secs_since_epoch < 0 ||
    typeof nanos_since_epoch !== 'number' ||
    !Number.isInteger(nanos_since_epoch) ||
    nanos_since_epoch < 0
  ) {
    throw new Error('a decision wait this page cannot read');
  }
  return { task, owner, subject, words, at: at as WireTime, raised_at: timeAt(raised_at) };
}

/** One of a project's schedules. */
export interface CronEntry {
  id: string;
  kind: unknown;
  prompt: string;
  description?: string;
  /**
   * The thread label the cron was created by, which is what decides the seat
   * that reads it: `None` targets the project orchestrator, so a row keeps
   * the orchestrator's set or its own label's - never the other's. The same
   * ownership rule the connector subscriptions carry.
   */
  team_role?: string | null;
  /** When it is next due, which is the fact the session's schedules section states. */
  next_fire: WireTime;
}

/** One agent as a view reads it: an orchestrator and a thread are the same row. */
export interface AgentRow {
  slot: SessionSlot;
  label: string;
  lifecycle: Lifecycle;
  /**
   * Which heal attempt is next while the seat is `Restarting`; `null` for
   * every other lifecycle, and for a server that predates the field.
   */
  heal_attempt: number | null;
  /** How many restarts a heal may make, for the row's "1 of 3". */
  heal_attempts: number | null;
  has_background_work: boolean;
  pending: PendingKind | null;
  pending_depth: number;
  /**
   * How many asks have ever arrived for the seat - **the ask's identity**,
   * so a client announces a new one once and an answer that shrinks the
   * batch is not news. Zero on a server that predates the field.
   */
  pending_seq: number;
  last_activity: WireTime | null;
  reason: string | null;
  /**
   * When the seat's newest turn ended in failure, filtered per view: `null`
   * once this view has shown the seat since the failure, or while it is
   * showing it now. A row that carries it is drawing a failure the reader
   * has not been shown.
   */
  failed_turn: WireTime | null;
  /**
   * Whether a session on the seat ended and the reader has not been shown
   * it since: the row's failure is the durable trace of a crash nobody
   * watched, and it is what tells a stalled-from-birth seat (which stays
   * parked) from one that should be started again.
   */
  died: boolean;
  /**
   * The non-default engine the seat's last launch resolved - `cli` for the
   * `claude` CLI - and `null` for the built-in `forge` engine and while the
   * seat holds no launch record: nothing has started it, or a failed launch
   * left none. **Never the project's configured engine**: the row states
   * what actually runs on the seat, and the rail draws its chip only from
   * this.
   *
   * A mixed install draws what each half understands: an older server's
   * `default` narrows to no engine, and a `forge` word this client knows
   * draws the old forge chip.
   */
  engine: EngineName | null;
  /**
   * The seat's own tree, home-shortened ("~/Projects/nazar"), when the
   * thread runs somewhere other than its project's directory - a thread the
   * orchestrator pointed at a sibling repo. `null` for an orchestrator, for
   * a thread in its project's own tree, and for one the server cannot
   * place, so a row carrying one is naming a tree its project's siblings do
   * not share.
   */
  tree: string | null;
  /**
   * The seat's OWN working tree, which is not the project's.
   *
   * A thread's is its worktree and the orchestrator's is the project's path,
   * so a row drawing `ProjectWire.work` instead names a different seat's
   * branch. `null` is a seat forge holds no directory for - a despawned
   * thread's label - and it draws nothing rather than borrowing the
   * project's read.
   */
  work: WorkState | null;
}

/** One project in `forge.toml`, as the roster reports it. */
export interface ProjectView {
  key: string;
  name: string;
  org: string;
  accounts: string[];
  fallback_accounts: string[];
  has_model: boolean;
  /**
   * The newest catalog session's `last_activity`: the transcript's
   * last-modified instant the catalog scan records, or `null` when the
   * project has none. It is what tells a project nothing has ever run in
   * from one whose session has gone.
   */
  last_activity: WireTime | null;
}

/**
 * One project row: the project, and the per-row reads the home draws it
 * from. The reads sit beside the project rather than on a seat, because a
 * home row is a project and a project is a row whether or not anything has
 * started it.
 */
export interface ProjectWire {
  project: ProjectView;
  /** The branch and count for the project's own tree. */
  work: WorkState;
  /** Whether a spawn here would find an account, beside `has_model`. */
  would_bind: boolean;
  /** The account the row chips, and its state. */
  chip: { account_name: string; state: ChipState } | null;
}

interface GatewayWire {
  ready: boolean;
  port: number;
  bind_error: string | null;
}

interface AccountLoadingRow {
  display_name: string;
  state: LoadingState;
  auth: string;
  /** A usage window is at its cap with the reset ahead: selection refuses it. */
  at_cap: boolean;
  /** The rotation holds the account out after a probe wrote a limit. */
  cooling: boolean;
}

interface AccountsWire {
  loading: AccountLoadingRow[];
  all_loaded: boolean;
  gateway: GatewayWire;
  usage: { display_name: string; snapshot: unknown }[];
}

/**
 * The account pool, narrowed where it enters.
 *
 * **One narrowing for two paths**: a home snapshot's `accounts` field and the
 * payload an `accounts_changed` frame carries are the same shape from the
 * server's one builder (`AccountPoolView`), so a client folding a frame and a
 * client reading the snapshot cannot draw different pools (rule 25).
 *
 * A piece this client cannot read defaults to its empty value rather than
 * failing the whole home: a missing `accounts` is a home with no pool stated,
 * exactly as the snapshot path has always read it.
 */
function accountsFrom(value: unknown): AccountsWire {
  return stable(value, () => {
    const data = (value ?? {}) as {
      all_loaded?: unknown;
      gateway?: unknown;
      usage?: unknown;
      loading?: unknown;
    };
    const gateway = (data.gateway ?? {}) as Record<string, unknown>;
    return {
      all_loaded: data.all_loaded === true,
      gateway: {
        ready: gateway['ready'] === true,
        port: typeof gateway['port'] === 'number' ? gateway['port'] : 0,
        bind_error: typeof gateway['bind_error'] === 'string' ? gateway['bind_error'] : null,
      },
      usage: Array.isArray(data.usage) ? (data.usage as AccountsWire['usage']) : [],
      loading: (Array.isArray(data.loading) ? data.loading : []).map((row) => {
        const held = row as { state?: unknown; at_cap?: unknown; cooling?: unknown };
        return {
          ...(row as AccountLoadingRow),
          state: narrow(typeof held.state === 'string' ? held.state : '', LOADING, 'loading'),
          at_cap: held.at_cap === true,
          cooling: held.cooling === true,
        };
      }),
    };
  });
}

/**
 * The pool an `accounts_changed` frame carries, or `null` when this update is
 * not one this client can fold.
 *
 * **A frame with no pool is an older server's wake-up.** The variant crossed as
 * the bare name before it carried the state, and a client that folded that into
 * an empty pool would draw "no accounts declared" over a live pool - so an
 * absent or unreadable payload falls through to the read it always asked for.
 */
export function accountsPayload(update: SessionUpdate): AccountsWire | null {
  if (typeof update === 'string') return null;
  const payload = (update as { accounts_changed?: unknown }).accounts_changed;
  if (payload === null || typeof payload !== 'object') return null;
  if (!Array.isArray((payload as { loading?: unknown }).loading)) return null;
  return accountsFrom(payload);
}

export interface DictateModel {
  role: string;
  file: string;
  state: DictateModelState;
}

export interface DictateWire {
  enabled: boolean;
  snapshot: { models: DictateModel[]; failure: DictateFailure | null };
}

/** The speaking role's switch. */
interface VoiceWire {
  enabled: boolean;
}

/**
 * One purpose's enrolment as the home lists it: the consumer's own name and
 * when it was enrolled and last released. **No wrapped blob is here** - the
 * list is read by every client, and the bytes stay behind a release.
 */
export interface BiometricPurpose {
  purpose: string;
  created_at: WireTime;
  last_used_at?: WireTime | null;
}

/** One device's enrolment: the id its client minted, its name, its purposes. */
export interface BiometricEnrolment {
  id: string;
  device: string;
  created_at: WireTime;
  purposes: BiometricPurpose[];
}

/**
 * The shared vault session: whether it holds its keys open and the idle bound
 * the config set. No token or key is here; the home band card and the vault
 * page draw it.
 */
export interface VaultWire {
  locked: boolean;
  idle_minutes: number | null;
}

export interface HomeWire {
  projects: ProjectWire[];
  agents: AgentRow[];
  /** One row per project for the fleet page: the counts and the misses. */
  fleet: FleetRow[];
  /**
   * Why the fleet's counts could not be read, in the server's own words, or
   * `null` when they were.
   *
   * **A failed boot is not an empty queue.** When the durable task store
   * could not be read, the server's fleet rows still ride (their seat facts
   * and doors do not depend on tasks) and this refusal says their
   * task-derived values are unknown: the home draws it above the rows rather
   * than replacing them, because "No projects yet" would read as a forge
   * with nothing to do. Absent on a server that predates the field, which
   * reads as a fleet that was read.
   */
  fleet_refused?: string | null;
  /**
   * The seats whose last turn finished while no client was showing them.
   * Nothing in the records can reconstruct this, so it is the one thing a
   * late subscriber cannot draw for itself.
   */
  unseen: SessionSlot[];
  accounts: AccountsWire;
  connectors: unknown;
  dictate: DictateWire;
  voice: VoiceWire;
  /** The forge build serving the socket, drawn as the header's `server` pair. */
  forge_version: string;
  forge_version_short: string;
  /**
   * The server run's own identity, minted once per process. **An ask's
   * number restarts with the process**, so a mark scoped by this cannot be
   * matched by a different run's ask. Empty on a server that predates it.
   */
  boot_id: string;
  /**
   * The service status the core holds, which the home draws above the band -
   * `null` when it holds none. It is the probe's own report reaching a late
   * subscriber: the probe fires once, before a client attaches, so a page
   * that only took the report off the update stream drew nothing for an
   * outage that was already up.
   */
  service_status: ServiceReport | null;
  /**
   * The device enrolments the home read carries, which the home band card and
   * the vault page draw. The list stays the home read's because the two
   * halves fail apart on the server, so a reader can tell "no device is
   * enrolled" from "the list could not be read".
   */
  biometric:
    { outcome: 'read'; value: BiometricEnrolment[] } | { outcome: 'failed'; value: string };
  /** The shared vault session's state, or `null` when no `[vault]` is set. */
  vault: VaultWire | null;
}

/** The lifecycles the core names. A value outside these is one this client is older than. */
const LIFECYCLES: Lifecycle[] = [
  'Sleeping',
  'Spawning',
  'Idle',
  'Running',
  'Attention',
  'AuthRequired',
  'Failed',
  'Restarting',
  'LoggedOut',
];

const LINK_KINDS: LinkKind[] = ['spec', 'plan', 'issue', 'pr', 'branch', 'path', 'other'];
const VERIFY_VALUES: ('user' | 'none')[] = ['user', 'none'];
const PENDING: PendingKind[] = [
  'question',
  'permission',
  'slack_draft',
  'browser_hand_off',
  'terminal_hand_off',
  'document_hand_off',
  'settings_write',
  'vault',
];
const LOADING: LoadingState[] = ['loading', 'ready', 'bailed'];
const GATES: Gate[] = ['in_repo', 'not_a_repository', 'gone', 'scanner_failed'];

/**
 * The states a project row's account chip can carry, mirroring
 * `SessionChipState`. A union rather than a string so `view.ts` matching
 * `rate_limited` is checked against the set: a rename on either side is a
 * compile error instead of a word that silently stops drawing.
 */
export type ChipState = 'normal' | 'at_cap' | 'bailed' | 'degraded' | 'rate_limited';
const CHIP_STATES: ChipState[] = ['normal', 'at_cap', 'bailed', 'degraded', 'rate_limited'];

/** One row's account chip, narrowed where it enters. Unstated reads as no
 *  chip; a state this client cannot name reads as `normal`. */
function chipFrom(chip: ProjectWire['chip'] | undefined): ProjectWire['chip'] {
  if (chip === null || chip === undefined) return null;
  return {
    account_name: typeof chip.account_name === 'string' ? chip.account_name : '',
    state: narrow(typeof chip.state === 'string' ? chip.state : '', CHIP_STATES, 'normal'),
  };
}

/** Every status the wire carries, for narrowing and for the board's lanes. */
export const TASK_STATUSES: TaskStatus[] = [
  'pending',
  'in_progress',
  'waiting',
  'completed',
  'failed',
  'canceled',
];

/** The marks a row carries when the payload states none. */
const NO_MARKS: Marks = {
  ready: false,
  in_review: false,
  overdue: false,
  stale: false,
  to_close: false,
};

/**
 * One entry of a project's `rows`, as a board row.
 *
 * The unions of literals are narrowed here, at the boundary, so every reader
 * downstream is exhaustive; a field the payload omits reads as the neutral
 * value the board draws rather than as `undefined` reaching its arithmetic.
 */
export function rowFrom(entry: unknown): BoardRow {
  return stable(entry, () => rowBuilt(entry));
}

/**
 * An id list from the wire: the strings of an array, anything else as none.
 * Repeated ids collapse to their first occurrence, so a keyed list keyed by
 * id never sees a duplicate.
 */
function idList(raw: unknown): string[] {
  if (!Array.isArray(raw)) return [];
  return [...new Set(raw.filter((id): id is string => typeof id === 'string'))];
}

/** One raw row as the board draws it, with no reuse of its own. */
function rowBuilt(entry: unknown): BoardRow {
  const raw = (entry ?? {}) as Record<string, unknown>;
  const task = (raw['task'] as Record<string, unknown> | undefined) ?? {};
  const history = historyFrom(raw['history']);
  return {
    task: {
      // Spread first, so a field this client is newer than the sender about
      // keeps whatever was sent and is only defaulted where it is absent.
      ...(task as unknown as Task),
      // The unions of literals every read narrows, the link kinds included.
      status: narrow(spelled(task['status']), TASK_STATUSES, 'pending'),
      kind: task['kind'] === 'standing' ? 'standing' : 'finite',
      verify:
        task['verify'] === null || task['verify'] === undefined
          ? null
          : narrow(task['verify'] as string, VERIFY_VALUES, 'none'),
      attested: attestedFrom(task['attested']),
      reserved: task['reserved'] === 'user' ? 'user' : null,
      estimate: estimateFrom(task['estimate']),
      cadence: estimateFrom(task['cadence']),
      request: requestFrom(task['request']),
      evidence: evidenceFrom(task['evidence']),
      version: typeof task['version'] === 'number' ? task['version'] : 0,
      links: linksFrom(task),
      active_form: (task['active_form'] ?? null) as string | null,
      detail: (task['detail'] ?? null) as string | null,
      owner: (task['owner'] ?? null) as SessionSlot | null,
      parent: (task['parent'] ?? null) as string | null,
      waiting_on: waitingFrom(task['waiting_on']),
      rank: (task['rank'] ?? null) as number | null,
      archived_at: (task['archived_at'] ?? null) as WireTime | null,
    },
    worked_secs: (raw['worked_secs'] as number | undefined) ?? 0,
    updated_secs_ago: (raw['updated_secs_ago'] as number | undefined) ?? 0,
    // A payload older than the field counts every owner as live: silence is
    // not a claim that the seat is gone.
    owner_live: raw['owner_live'] !== false,
    wait_secs: typeof raw['wait_secs'] === 'number' ? raw['wait_secs'] : null,
    forgotten: raw['forgotten'] === true,
    marks: (raw['marks'] as Marks | undefined) ?? NO_MARKS,
    rollup: (raw['rollup'] as [number, number] | null | undefined) ?? null,
    // Narrowed like every other string on the row: the backlog names a group
    // from it, and a non-string must read as none rather than reach a trim.
    parent_subject: typeof raw['parent_subject'] === 'string' ? raw['parent_subject'] : null,
    blocks: idList(raw['blocks']),
    // A capture or a server older than the field carries none: an empty
    // history draws the drawer without the section rather than throwing.
    history,
    // A server older than the field carries no count, and the whole trail
    // is what it sent: the list's own length is the total then, which is
    // what `row.history_total > row.history.length` reads as no cap.
    history_total: historyTotalFrom(raw['history_total'], history.length),
  };
}

/**
 * A `tasks_changed` frame's task set, counted into the fleet row it names.
 *
 * **Three of the fleet row's figures are the task set's own**: the ready
 * queue, the waits on the person and the row count. The frame carries the
 * whole set, so a task write is applied here rather than answered with a whole
 * home read (rule 32; the read was ~198 KB at 1.82/s - #3063). `live_threads`,
 * the marks and the misses are the server's own derivation and stay what the
 * last read said, refreshed by the floor's read.
 */
export function applyFleetCounts(
  wire: HomeWire | null,
  project: string,
  tasks: readonly unknown[],
): HomeWire | null {
  if (wire === null) return null;
  const at = wire.fleet.findIndex((row) => row.project === project);
  // A project the drawn home does not hold has nowhere to apply into: the
  // caller still owes a read (#3074 review).
  if (at === -1) return null;
  let queue = 0;
  let waitingOnUser = 0;
  for (const entry of tasks) {
    const task = (typeof entry === 'object' && entry !== null ? entry : {}) as Record<
      string,
      unknown
    >;
    const status = task['status'];
    const owner = task['owner'];
    const reserved = task['reserved'];
    const waiting = waitingFrom(task['waiting_on']);
    // **The server's own rule** (`tasks::parked_on_user`): a verification
    // wait parks on the person only when the row carries its own gate; any
    // other verification park is a plain wait (#3074 review).
    const onUser =
      waiting !== null &&
      (waiting.verification ? task['verify'] === 'user' : waiting.kind === 'user');
    if (onUser && status === 'waiting') waitingOnUser += 1;
    if (
      status === 'pending' &&
      (owner === null || owner === undefined) &&
      reserved !== 'user' &&
      waiting === null
    ) {
      queue += 1;
    }
  }
  const fleet = [...wire.fleet];
  const held = fleet[at];
  if (held === undefined) return wire;
  fleet[at] = { ...held, queue, waiting_on_user: waitingOnUser, rows: tasks.length };
  return { ...wire, fleet };
}

/** The row's whole transition count, never below what the row carries. */
function historyTotalFrom(raw: unknown, shown: number): number {
  return typeof raw === 'number' && Number.isInteger(raw) && raw >= shown ? raw : shown;
}

/** A value as the string `narrow` takes: anything else spells nothing. */
function spelled(raw: unknown): string {
  return typeof raw === 'string' ? raw : '';
}

/**
 * The references a row carries. **Total**: a payload carrying `links` as
 * anything but an array of objects reads as no links rather than throwing
 * inside the read, because a page that throws while drawing draws nothing.
 */
function linksFrom(task: Record<string, unknown>): TaskLinkWire[] {
  const held = Array.isArray(task['links']) ? task['links'] : [];
  return held
    .filter((link): link is Record<string, unknown> => typeof link === 'object' && link !== null)
    .map((link) => {
      const spelled = link as unknown as TaskLinkWire;
      return {
        ...spelled,
        kind: narrow(spelled.kind, LINK_KINDS, 'other'),
      };
    });
}

/**
 * An ask record, where the row carries one. An option list with a member
 * this client cannot read drops that member rather than the record: the
 * question is what it draws, and a lost option is a choice it does not
 * offer.
 */
function requestFrom(raw: unknown): RequestWire | null {
  if (raw === null || raw === undefined || typeof raw !== 'object') return null;
  const held = raw as Record<string, unknown>;
  if (typeof held['question'] !== 'string') return null;
  const options = Array.isArray(held['options'])
    ? held['options'].filter((option): option is string => typeof option === 'string')
    : [];
  const kind =
    held['kind'] === 'clarification' || held['kind'] === 'exception' || held['kind'] === 'teaching'
      ? held['kind']
      : 'decision';
  return {
    kind,
    question: held['question'],
    options,
    class: typeof held['class'] === 'string' ? held['class'] : null,
  };
}

/** What a completion rests on, where the row carries a claim. */
function evidenceFrom(raw: unknown): EvidenceWire | null {
  if (raw === null || raw === undefined || typeof raw !== 'object') return null;
  const held = raw as Record<string, unknown>;
  const text = (key: string): string | null => (typeof held[key] === 'string' ? held[key] : null);
  return {
    orchestrator_verified: text('orchestrator_verified'),
    excerpt: text('excerpt'),
    verified_at: (held['verified_at'] as WireTime | null | undefined) ?? null,
    problem: text('problem'),
  };
}

/**
 * A row's history as this client reads it. **Total, like the links reader**:
 * a payload carrying `history` as anything but an array of objects reads as
 * no history, and each entry's unions are narrowed HERE, at the boundary,
 * exactly as lifecycle and links are - a `to` outside the six states reads
 * as `pending`, and a `from` outside them as `pending` too, which only
 * decides between "created" and "moved" in the drawer's words.
 */
function historyFrom(raw: unknown): BoardTransition[] {
  const held = Array.isArray(raw) ? raw : [];
  return held
    .filter((step): step is Record<string, unknown> => typeof step === 'object' && step !== null)
    .map((step) => {
      const from = step['from'];
      return {
        from:
          from === null || from === undefined
            ? null
            : narrow(spelled(from), TASK_STATUSES, 'pending'),
        to: narrow(spelled(step['to']), TASK_STATUSES, 'pending'),
        at: (step['at'] ?? { secs_since_epoch: 0, nanos_since_epoch: 0 }) as WireTime,
        by: byFrom(step['by']),
      };
    });
}

/** One transition's mover, narrowed to the shapes this client draws. */
function byFrom(raw: unknown): ByWire {
  if (raw === 'user') return 'user';
  if (raw === 'system') return 'system';
  if (typeof raw === 'object' && raw !== null && 'seat' in raw) {
    return raw as { seat: SessionSlot };
  }
  return 'unknown';
}

/** The estimate as this client reads it: its words and measure, or none. */
function estimateFrom(raw: unknown): Task['estimate'] {
  const held = raw as { words?: unknown; secs?: unknown } | null | undefined;
  if (held === null || held === undefined) return null;
  return typeof held.words === 'string' && typeof held.secs === 'number'
    ? { words: held.words, secs: held.secs }
    : null;
}

/**
 * The orchestrator's attestation, where the row carries one. A record without
 * its quoted evidence is not an attestation this client can draw, so it reads
 * as none rather than as a blank claim.
 */
function attestedFrom(raw: unknown): { evidence: string; at: WireTime } | null {
  if (raw === null || raw === undefined) return null;
  const held = raw as { evidence?: unknown; at?: unknown };
  if (typeof held.evidence !== 'string') return null;
  return { evidence: held.evidence, at: held.at as WireTime };
}

/** A wire time the payload states readably, else none. */
export function timeAt(raw: unknown): WireTime | null {
  if (typeof raw !== 'object' || raw === null) return null;
  const held = raw as Record<string, unknown>;
  const secs = held['secs_since_epoch'];
  const nanos = held['nanos_since_epoch'];
  return typeof secs === 'number' &&
    Number.isInteger(secs) &&
    secs >= 0 &&
    typeof nanos === 'number' &&
    Number.isInteger(nanos) &&
    nanos >= 0
    ? { secs_since_epoch: secs, nanos_since_epoch: nanos }
    : null;
}

/** A wait's deadline, where the payload states one this client can run. */
function deadlineFrom(raw: unknown): DeadlineWire | null {
  if (typeof raw !== 'object' || raw === null) return null;
  const held = raw as Record<string, unknown>;
  const at = timeAt(held['at']);
  const fallback = held['default'];
  if (at === null) return null;
  if (fallback !== 'escalate' && fallback !== 'expire' && fallback !== 'reask') return null;
  return { at, default: fallback };
}

/** The person's deferral, where the payload states one this client can read. */
function snoozeFrom(raw: unknown): SnoozeWire | null {
  if (typeof raw !== 'object' || raw === null) return null;
  const held = raw as Record<string, unknown>;
  const since = timeAt(held['since']);
  if (since === null) return null;
  const until = held['until'];
  if (until === 'activity') return { until: 'activity', since };
  if (typeof until !== 'object' || until === null) return null;
  const at = timeAt((until as Record<string, unknown>)['at']);
  return at === null ? null : { until: { at }, since };
}

/**
 * A row's wait, with `parked` defaulted: a server older than the field sends
 * none, and "not parked" is what its silence meant. `kind`, `detail` and
 * `question` are narrowed here, at the boundary: a kind this client is
 * older than reads as null and draws the chip chain's plain `waiting`
 * fallback, and a field that is not a string reads as none - never as a
 * value a renderer would throw on.
 */
function waitingFrom(raw: unknown): WaitingWire | null {
  if (raw === null || raw === undefined) return null;
  const held = raw as WaitingWire;
  const kind =
    held.kind === 'user' ||
    held.kind === 'dependency' ||
    held.kind === 'resource' ||
    held.kind === 'orchestrator'
      ? held.kind
      : null;
  return {
    ...held,
    kind,
    detail: typeof held.detail === 'string' ? held.detail : null,
    question: typeof held.question === 'string' ? held.question : null,
    // The fields this client words on a line are narrowed here too: a legacy
    // lone string `on` is one blocker, matching `chat/forge.ts`; any other
    // malformed value (a number, an object) reads as no blockers rather than
    // `waiting on undefined`.
    on: typeof held.on === 'string' ? [held.on] : idList(held.on),
    verification: held.verification === true,
    parked: held.parked === true,
    // **The stamped sub-objects are narrowed at the boundary as well.** The
    // window reads `due.at` and `snoozed.until.at` past an optional chain
    // that guards only the outer key, so a malformed one would throw inside
    // the derivation and take the whole window with it.
    since: timeAt(held.since),
    raised_at: timeAt(held.raised_at),
    due: deadlineFrom(held.due),
    acknowledged_at: timeAt(held.acknowledged_at),
    snoozed: snoozeFrom(held.snoozed),
  };
}

/**
 * The engine a row states, narrowed where it enters.
 *
 * Unstated - a server that predates the field - and a word this client is
 * older than both read as no engine, which draws no chip: the same row a
 * seat holding no launch record gets, and never a guess.
 */
function engineFrom(engine: unknown): EngineName | null {
  return engine === 'cli' || engine === 'forge' ? engine : null;
}

/**
 * The snapshot as the types above describe it, with a value outside the
 * shipped set turned into a known one.
 *
 * **The members that are a union of literals are narrowed HERE and not in a
 * renderer.** `markOf`'s switch is exhaustive so that a lifecycle added to
 * the core fails a build until its mark is written; a `default` arm would
 * trade that for a state that silently draws the neutral mark forever. So
 * the unknown value is caught where it enters, and the renderer keeps the
 * compile-time guarantee.
 *
 * A fallback is the least-alarming member rather than the true one: an
 * unknown lifecycle is a client older than its server, and a row that says
 * `idle` is drawn without claiming a state the session may not be in.
 */
/** The rows a home that states no voice, seats or fleet draws. **Shared**,
 *  so the narrowed record's empty lists keep one identity. */
const NO_AGENTS: AgentRow[] = [];
const NO_PROJECTS: ProjectWire[] = [];
const NO_FLEET: FleetRow[] = [];
const NO_UNSEEN: SessionSlot[] = [];
const NO_WAITS: AttentionRow[] = [];
/** A server that predates the voice section sends none, which reads as off:
 *  nothing this client can do turns on a role the core does not offer. */
const NO_VOICE: VoiceWire = { enabled: false };
/** A server that predates dictation states none, which draws the empty
 *  snapshot its models section already draws. */
const NO_DICTATE: DictateWire = {
  enabled: false,
  snapshot: { models: [], failure: null },
};
/** A server older than the enrolment list states none, which reads as no
 *  device enrolled. */
const NO_BIOMETRIC: HomeWire['biometric'] = { outcome: 'read', value: [] };
/** One seat as the home draws it, narrowed once and reused while it is the
 *  same record. */
function agentRow(agent: AgentRow): AgentRow {
  return stable(agent, () => ({
    ...agent,
    lifecycle: narrow(agent.lifecycle, LIFECYCLES, 'Idle'),
    // A server that predates the heal states neither, and a count the row
    // reads must never arrive as `undefined`.
    heal_attempt: typeof agent.heal_attempt === 'number' ? agent.heal_attempt : null,
    heal_attempts: typeof agent.heal_attempts === 'number' ? agent.heal_attempts : null,
    pending: agent.pending === null ? null : narrow(agent.pending, PENDING, 'permission'),
    pending_seq: typeof agent['pending_seq'] === 'number' ? agent['pending_seq'] : 0,
    // A server old enough not to state the failure leaves the field out,
    // and it must read as `null` rather than as a failure.
    failed_turn: agent.failed_turn ?? null,
    // Same shape: a server that never states the death must read as no
    // death, not as one nobody has been shown.
    died: agent.died === true,
    // Unstated reads as no engine, which draws no chip - the row a seat
    // with no launch record already gets.
    engine: engineFrom(agent.engine),
    // And the tree: unstated or blank reads as no tree, never as a name.
    tree: typeof agent.tree === 'string' && agent.tree !== '' ? agent.tree : null,
    // The gate inside the seat's tree, which is the one member of it that is
    // a union of literals: `WorkState` is a struct, so there is nothing else
    // in it to narrow and a shape test over the object would discriminate
    // nothing. The gate is what a row's `what` cell falls back on.
    work:
      agent.work === null
        ? null
        : { ...agent.work, gate: narrow(agent.work.gate, GATES, 'in_repo') },
  }));
}

/** One project as the home draws it, narrowed once and reused while it is
 *  the same record. */
function projectRow(row: ProjectWire): ProjectWire {
  return stable(row, () => ({
    ...row,
    work: { ...row.work, gate: narrow(row.work?.gate, GATES, 'in_repo') },
    chip: chipFrom(row.chip),
  }));
}

/** One decision wait, dropped when it is a shape this client cannot read. */
function attentionRow(item: unknown): AttentionRow | null {
  return stable(item, () => {
    // **One unreadable wait is dropped, not the home.** A bad item would
    // otherwise fail the whole snapshot and leave every page on a read it
    // never recovers from; the rest of the fleet is still true.
    try {
      return attentionFrom(item);
    } catch (why) {
      console.warn('a decision wait this page cannot read was dropped', why);
      return null;
    }
  });
}

/** One fleet row as the home draws it, narrowed once and reused while it is
 *  the same record. */
function fleetRow(row: FleetRow): FleetRow {
  return stable(row, () => ({
    ...row,
    rows: typeof row.rows === 'number' ? row.rows : 0,
    // The misses are the one member here that is a union of shapes rather
    // than a union of literals, so they are narrowed by `missFrom` rather
    // than by `narrow` - and a shape this client is older than survives as
    // `unknown` rather than vanishing.
    // A list this client cannot read draws no rows rather than failing the
    // whole read. **A row's `rows` may be absent** - a v8 server answers a v9
    // client's home without it - and a header that summed `undefined` would
    // draw `NaN tasks`, so it reads as none.
    attention: Array.isArray(row.attention)
      ? stable(row.attention, () =>
          row.attention.flatMap((item) => {
            const wait = attentionRow(item);
            return wait === null ? [] : [wait];
          }),
        )
      : NO_WAITS,
    misses: (Array.isArray(row.misses) ? row.misses : []).map(missFrom),
  }));
}

function voiceOf(voice: VoiceWire | null | undefined): VoiceWire {
  if (voice === null || voice === undefined) return NO_VOICE;
  return stable(voice, () => ({
    enabled: voice.enabled === true,
  }));
}

function dictateOf(dictate: DictateWire | null | undefined): DictateWire {
  if (dictate === null || dictate === undefined) return NO_DICTATE;
  return stable(dictate, () => ({
    ...dictate,
    snapshot: {
      ...dictate.snapshot,
      failure: dictate.snapshot?.failure ?? null,
      models: (Array.isArray(dictate.snapshot?.models) ? dictate.snapshot.models : []).map(
        (model) => ({
          ...model,
          state: modelStateFrom(model.state),
        }),
      ),
    },
  }));
}

function biometricOf(value: unknown): HomeWire['biometric'] {
  if (value === null || value === undefined) return NO_BIOMETRIC;
  return stable(value, () => biometricFrom(value));
}

/**
 * Point the narrowing at the draw a page kept.
 *
 * **A content-equal read keeps the drawn wire, but the narrowing has just
 * built a fresh tree from the read's own objects.** Rebound here, the next
 * patch's untouched entries narrow back into the drawn tree instead of into
 * that fresh one, so the identity check holds and the page draws nothing it
 * already draws. The walk pairs the raw record with the drawn one entry for
 * entry, which equal content makes the same shape and order; a list whose
 * length differs was narrowed by more than a copy (an unreadable wait is
 * dropped) and is left alone.
 */
export function rebindHome(raw: unknown, wire: HomeWire): void {
  if (typeof raw !== 'object' || raw === null) return;
  const held = raw as Record<string, unknown>;
  bind(held, wire);
  bindEntries(held['agents'], wire.agents);
  bindEntries(held['projects'], wire.projects);
  bindEntries<FleetRow>(held['fleet'], wire.fleet, (entry, drawn) => {
    const source = (entry as { attention?: unknown } | null)?.attention;
    bindEntries(source, drawn.attention);
  });
  bind(held['accounts'], wire.accounts);
  bind(held['voice'], wire.voice);
  bind(held['dictate'], wire.dictate);
  bind(held['biometric'], wire.biometric);
  bind(held['service_status'], wire.service_status);
}

/** Bind each raw entry to the drawn one it narrowed into, when the two lists
 *  are the same length. */
function bindEntries<T>(
  raw: unknown,
  drawn: readonly T[],
  also?: (entry: unknown, drawn: T) => void,
): void {
  if (!Array.isArray(raw) || raw.length !== drawn.length) return;
  // `Array.isArray` narrows to `any[]`; the list crossing here is JSON, so it
  // is re-typed once rather than leaking `any`.
  const list: unknown[] = raw;
  bind(list, drawn);
  for (let at = 0; at < list.length; at += 1) {
    const entry = list[at];
    const narrowed = drawn[at];
    if (narrowed === undefined) continue;
    bind(entry, narrowed);
    also?.(entry, narrowed);
  }
}

export function homeFrom(data: HomeWire): HomeWire {
  return stable(data, () => ({
    ...data,
    // A server older than the epoch states none: an empty scope, which no
    // real boot id can equal, so its asks read as news only after the first
    // read seeds them.
    boot_id: typeof data.boot_id === 'string' ? data.boot_id : '',
    // Absent, or carrying nothing wordable, reads as no report: the banner
    // must not draw a line it cannot word, and a severity outside the two is
    // the warning every producer defaults to.
    service_status: stable(data.service_status, () => reportFrom(data.service_status)),
    agents: Array.isArray(data.agents)
      ? stable(data.agents, () => data.agents.map(agentRow))
      : NO_AGENTS,
    projects: Array.isArray(data.projects)
      ? stable(data.projects, () => data.projects.map(projectRow))
      : NO_PROJECTS,
    // The renderer calls `some` on this one, so a page handed no list reads
    // as no unseen marks rather than throwing inside a draw.
    unseen: Array.isArray(data.unseen) ? data.unseen : NO_UNSEEN,
    // A server that could not read the task store states why, and its words
    // are what the page draws in the fleet's place. Absent is a fleet that
    // was read, which is what every server before the field meant.
    fleet_refused:
      typeof data.fleet_refused === 'string' && data.fleet_refused !== ''
        ? data.fleet_refused
        : null,
    fleet: Array.isArray(data.fleet)
      ? stable(data.fleet, () => data.fleet.map(fleetRow))
      : NO_FLEET,
    accounts: accountsFrom(data.accounts),
    voice: voiceOf(data.voice),
    dictate: dictateOf(data.dictate),
    biometric: biometricOf(data.biometric),
    vault: vaultFrom(data.vault),
  }));
}

/** The vault state, narrowed where it enters: unstated reads as no vault. */
function vaultFrom(value: unknown): VaultWire | null {
  if (value === null || typeof value !== 'object') return null;
  const held = value as Record<string, unknown>;
  return {
    locked: held['locked'] === true,
    idle_minutes: typeof held['idle_minutes'] === 'number' ? held['idle_minutes'] : null,
  };
}

/**
 * The enrolment list, narrowed where it enters.
 *
 * A server older than the field states none, which reads as no device
 * enrolled - nothing could have enrolled there. A read whose value is not a
 * list is the failed half rather than an empty one: "no device is enrolled"
 * and "the list could not be read" are different sentences on the home read.
 */
function biometricFrom(value: unknown): HomeWire['biometric'] {
  const held =
    value !== null && typeof value === 'object' ? (value as Record<string, unknown>) : null;
  if (held === null) return { outcome: 'read', value: [] };
  if (held['outcome'] === 'failed') {
    return { outcome: 'failed', value: typeof held['value'] === 'string' ? held['value'] : '' };
  }
  if (held['outcome'] !== 'read' || !Array.isArray(held['value'])) {
    return {
      outcome: 'failed',
      value: 'the enrolment list arrived in a shape this build cannot read',
    };
  }
  const entries: BiometricEnrolment[] = [];
  for (const entry of held['value']) {
    const parsed = biometricEntry(entry);
    if (parsed === null) {
      return {
        outcome: 'failed',
        value: 'the enrolment list held an entry this build cannot read',
      };
    }
    entries.push(parsed);
  }
  return { outcome: 'read', value: entries };
}

/**
 * One enrolment's fields, checked where they enter. The id and device are
 * validated as strings, the stamps as wire times and each purpose entry as
 * its own record; an entry this build cannot read fails the read rather than
 * being dropped. The vault page dereferences each purpose's stamps.
 */
function biometricEntry(value: unknown): BiometricEnrolment | null {
  const held =
    value !== null && typeof value === 'object' ? (value as Record<string, unknown>) : null;
  if (held === null) return null;
  if (typeof held['id'] !== 'string' || typeof held['device'] !== 'string') return null;
  const created = timeAt(held['created_at']);
  if (created === null) return null;
  if (!Array.isArray(held['purposes'])) return null;
  const purposes: BiometricPurpose[] = [];
  for (const raw of held['purposes']) {
    const parsed = biometricPurpose(raw);
    if (parsed === null) return null;
    purposes.push(parsed);
  }
  return { id: held['id'], device: held['device'], created_at: created, purposes };
}

/** One purpose's record, narrowed to the stamps the vault page reads. */
function biometricPurpose(value: unknown): BiometricPurpose | null {
  const held =
    value !== null && typeof value === 'object' ? (value as Record<string, unknown>) : null;
  if (held === null) return null;
  const purpose = held['purpose'];
  if (typeof purpose !== 'string') return null;
  const created = timeAt(held['created_at']);
  if (created === null) return null;
  const last = held['last_used_at'];
  if (last === undefined) return { purpose, created_at: created };
  if (last === null) return { purpose, created_at: created, last_used_at: null };
  const lastUsed = timeAt(last);
  if (lastUsed === null) return null;
  return { purpose, created_at: created, last_used_at: lastUsed };
}

/**
 * The folds that draw a home field from the frame that carries it.
 *
 * **A fold is only for a value the frame carries exactly.** A frame that
 * lacks the field, or whose value a drawn row cannot reproduce, is left to
 * the read: the failure direction is a read rather than a wrong value on
 * screen. Each reader below answers `null` for every shape this build cannot
 * read, and the caller keeps its read on `null`.
 */

/** The shared vault session's lock, when the frame is one. */
export function vaultLockFrame(update: SessionUpdate): boolean | null {
  if (typeof update === 'string') return null;
  const payload = (update as { vault_lock_changed?: { locked?: unknown } }).vault_lock_changed;
  if (payload === undefined) return null;
  return typeof payload.locked === 'boolean' ? payload.locked : null;
}

/** The device enrolments, whole, when the frame is one. */
export function biometricFrame(update: SessionUpdate): unknown[] | null {
  if (typeof update === 'string') return null;
  const payload = (update as { biometric_enrolments_changed?: { enrolments?: unknown } })
    .biometric_enrolments_changed;
  if (payload === undefined) return null;
  return Array.isArray(payload.enrolments) ? payload.enrolments : null;
}

/**
 * One prompt's place in its life, when the frame is one.
 *
 * **The `uuid` is the prompt's identity**, and a fold that counts prompts
 * needs it: one queued behind a running turn is a second prompt, and a
 * terminal names which one it ends. A frame that names none is one this build
 * cannot count, so the read is kept.
 */
export function promptLifecycleFrame(
  update: SessionUpdate,
): { slot: SessionSlot; uuid: string; state: PromptState; origin: LifecycleOrigin } | null {
  if (typeof update === 'string') return null;
  const payload = (
    update as { prompt_lifecycle?: { uuid?: unknown; state?: unknown; source?: unknown } }
  ).prompt_lifecycle;
  if (payload === undefined || typeof payload.uuid !== 'string') return null;
  const slot = slotOf(update);
  if (slot === null) return null;
  return {
    slot,
    uuid: payload.uuid,
    state: promptStateFrom(payload.state),
    origin: lifecycleOriginFrom(payload.source),
  };
}

/** The CLI's background registry, as the fact a row draws, when the frame is one. */
export function backgroundWorkFrame(
  update: SessionUpdate,
): { slot: SessionSlot; has: boolean } | null {
  if (typeof update === 'string') return null;
  const payload = (update as { chat_appended?: { msg?: unknown } }).chat_appended;
  if (payload === undefined) return null;
  const msg = payload.msg;
  if (msg === null || typeof msg !== 'object') return null;
  const frame = msg as Record<string, unknown>;
  if (frame['type'] !== 'system' || frame['subtype'] !== 'background_tasks_changed') return null;
  const tasks = frame['tasks'];
  if (!Array.isArray(tasks)) return null;
  const slot = slotOf(update);
  if (slot === null) return null;
  return { slot, has: tasks.length > 0 };
}

/** Apply the core's held service report to the drawn home, without a read. */
export function applyServiceStatus(wire: HomeWire | null, report: ServiceReport): HomeWire | null {
  if (wire === null) return null;
  return { ...wire, service_status: report };
}

/** Apply the vault's lock to the drawn home, without a read. */
export function applyVaultLock(wire: HomeWire | null, locked: boolean): HomeWire | null {
  // A home that states no vault has nowhere to put the move: the read is the
  // failure direction.
  if (wire === null || wire.vault === null) return null;
  return { ...wire, vault: { ...wire.vault, locked } };
}

/** Apply the enrolment list to the drawn home, without a read. */
export function applyBiometric(
  wire: HomeWire | null,
  enrolments: readonly unknown[],
): HomeWire | null {
  if (wire === null) return null;
  return { ...wire, biometric: biometricFrom({ outcome: 'read', value: enrolments }) };
}

/**
 * One seat's agent row folded through `update`.
 *
 * Returns `null` when the home or the row is absent, and the same `wire` when
 * `update` answers the row it was handed - so a caller can tell a frame it
 * consumed from one it could not apply (`null`).
 */
function updateAgent(
  wire: HomeWire | null,
  slot: SessionSlot,
  update: (held: AgentRow) => AgentRow,
): HomeWire | null {
  if (wire === null) return null;
  const at = wire.agents.findIndex((agent) => sameSlot(agent.slot, slot));
  if (at === -1) return null;
  const held = wire.agents[at];
  if (held === undefined) return null;
  const next = update(held);
  if (next === held) return wire;
  const agents = [...wire.agents];
  agents[at] = next;
  return { ...wire, agents };
}

/**
 * Apply one seat's lifecycle to the drawn home, without a read.
 *
 * `touched` is the moment the frame states the row moved at, where it states
 * one (`started`): the old read refreshed the row's "last moved" from the
 * server's own stamp, and a later-attached page must not draw an age older
 * than the turn it is watching.
 *
 * Returns the same `wire` when the row already reads this way, so a caller
 * can tell a frame it consumed from a frame it could not apply (`null`).
 */
export function applyLifecycle(
  wire: HomeWire | null,
  slot: SessionSlot,
  lifecycle: Lifecycle,
  touched: WireTime | null = null,
): HomeWire | null {
  return updateAgent(wire, slot, (held) =>
    held.lifecycle === lifecycle && touched === null
      ? held
      : { ...held, lifecycle, ...(touched === null ? {} : { last_activity: touched }) },
  );
}

/**
 * Apply the CLI's background registry to one seat's row, without a read.
 *
 * Returns the same `wire` when the row already reads this way, like
 * [`applyLifecycle`].
 */
export function applyBackgroundWork(
  wire: HomeWire | null,
  slot: SessionSlot,
  has: boolean,
): HomeWire | null {
  return updateAgent(wire, slot, (held) =>
    held.has_background_work === has ? held : { ...held, has_background_work: has },
  );
}
