/**
 * A turn's messages, folded into the units a view draws.
 *
 * **This is the fold, and it is the client's.** It was `forge-server`'s until
 * the grouping moved here, and it is a port of `transcript.rs` rather than a
 * second design: the rules it folds by - the row a call is summarised under,
 * the status a run reports, which calls break a run - are that file's rules,
 * moved. A client that restated them would draw the same turn two ways the
 * first time either changed.
 *
 * Eight places it deliberately differs from the view it replaced, and each is
 * a decision rather than an accident:
 *
 * - a mutation folds as an `edit` family inside the run instead of breaking
 *   it;
 * - peer traffic and calls share one list: a message does not close the calls
 *   above it, and no row ever moves - every row keeps its arrival place;
 * - a thinking block draws as a row of that list, where that view has no
 *   row for one at all - its arm only sets a running status and counts
 *   characters;
 * - a question the assistant asked is a card rather than a call;
 * - an envelope that is not agent traffic is a notice rather than the reader's
 *   own turn, and the three external kinds that carry something to read - a
 *   cron fire, a Slack message, a Gotify push - join the list as rows of
 *   their own kind, the same shape every other row draws;
 * - a monitor's call joins the run as a plain call row, where that view
 *   stands its lifecycle block alone and breaks the run at it - the shape is
 *   the divergence, and rule 25 leaves no row skipped;
 * - a compaction boundary is a row at the cut, where that view draws none:
 *   the count is that view's marker, the cut is unmarked there, and this
 *   fold's `push` ends a run of calls at it;
 * - a hook's own lifecycle draws as one row per run, where that view's arm
 *   for those three frames is a no-op. Its summary chip - the one other hook
 *   surface it has - is matched here rather than dropped, and no capture holds
 *   that chip and a run's own frames together.
 *
 * **And a dispatched agent's frames are not the conversation either.** A
 * sub-agent's prose and calls belong to the SUBAGENTS surface, and drawn here
 * they duplicate that surface inside every turn that used one.
 */

import { changeNoun } from './change';
import { taskStatus, type CallStatus } from './families';
import { addJoinFrame, isDispatched, seedJoin, settleStops } from './join';
import {
  blocksOf,
  bodyOf,
  leafOf,
  omittedRecord,
  type Block,
  type Denial,
  type ProviderState,
  type TaskFact,
  type ToolLeaf,
} from './leaves';
import { formatRateLimitSummary, rateLimitNoticeKey } from './rate-limit';
import { firstLine, isSlackId, joinedLine, previewText, stripEscapes, withoutMarks } from './text';

/**
 * The facts a single turn's fold needs from the whole page it sits in.
 *
 * **Page-level, because a prompt opens a turn.** A job started in one prompt
 * and stopped in the next has its launch in an earlier turn than its stop; a
 * sub-agent's ending arrives in a later turn than the dispatch that opened it.
 * A fold that resolved either within the turn it was folding would draw a
 * stray row, or the wrong one. The held turns are the page, and `fold` reads
 * these.
 */
export interface PageFacts {
  /** The task a stop ended, by the call it settled - only calls whose
   * `tool_use` the page holds, because those are the rows a mark can land on. */
  settled: ReadonlyMap<string, string>;
  /** The stop calls whose target the page holds, by the stop's own call id:
   * the stops drawn on a call's row rather than as rows of their own. */
  drawn: ReadonlySet<string>;
  /** The `Task`/`Agent` dispatch calls the page holds, by call id: a task
   * ending naming one of these draws on that dispatch's row rather than as a
   * notice of its own. */
  dispatches: ReadonlySet<string>;
  /** Whether the seat holds a vault ask, which decides an in-flight vault
   * call's waiting-versus-running chip. */
  vaultAskPending: boolean;
  /** The vault-family calls the page holds, by call id: a pending-ask flip
   * only changes these calls' chips, so only their turns re-fold. */
  vaultCalls: ReadonlySet<string>;
}

/** What a page with no facts gets: one shared value, so its turns memoize as they did before. */
export const NO_FACTS: PageFacts = {
  settled: new Map(),
  drawn: new Set(),
  dispatches: new Set(),
  vaultAskPending: false,
  vaultCalls: new Set(),
};

/**
 * The page facts the held turns carry, resolved as a folded turn reads them.
 *
 * **Carried per turn, not walked per frame**: the derive that asks this sits in
 * the live path, and a walk of the page per arriving frame is the cost the
 * carry exists to delete (`fold-cost.test.ts`). Only a turn that grew is
 * extended, and only by the frames it gained.
 *
 * The frames are read by the same `addJoinFrame` the strip uses, so the two
 * cannot disagree on a launch's link or a stop's success. The dispatch set is
 * the join's own held calls filtered by name, so it is the calls whose ROWS
 * the page holds and no others.
 */
export function pageFactsOf(turns: readonly { messages: readonly unknown[] }[]): PageFacts {
  const pages = turns.map((turn) => carriedValue(turn, 'stops', seedJoin, addJoinFrame));
  const merged = seedJoin();
  // The CLI's own link first, then a launch sentence only where nothing has
  // spoken: first-write-wins keeps a later tool result that merely QUOTES the
  // sentence from stealing the task from the call that launched it.
  for (const facts of pages) {
    for (const [task, call] of facts.owners) {
      if (facts.strong.has(task)) merged.owners.set(task, call);
    }
  }
  for (const facts of pages) {
    for (const [task, call] of facts.owners) {
      if (!facts.strong.has(task) && !merged.owners.has(task)) merged.owners.set(task, call);
    }
  }
  for (const facts of pages) {
    for (const id of facts.held) merged.held.add(id);
    // The names are what the dispatch set is filtered by, so they merge with
    // the calls rather than being left per turn.
    for (const [call, name] of facts.names) merged.names.set(call, name);
    for (const [stop, task] of facts.asks) merged.asks.set(stop, task);
    for (const [stop, ok] of facts.answers) merged.answers.set(stop, ok);
  }
  // **The page's own rows are the only place a mark can land.** A page cut
  // through a turn can hold a launch's result without its call, and a stop
  // resolved onto a call no row carries would vanish - so it draws instead
  // (rule 25).
  const settled = new Map<string, string>();
  const drawn = new Set<string>();
  for (const { stop, task, call } of settleStops(merged)) {
    if (call === null || !merged.held.has(call)) continue;
    settled.set(call, task);
    drawn.add(stop);
  }
  // The pages' dispatches: held calls whose own name says they opened an
  // instance. A name the CLI reports some other way stays out, so an ending
  // naming it keeps its own row.
  const dispatches = new Set<string>();
  for (const [call, name] of merged.names) {
    if (merged.held.has(call) && (name === 'Task' || name === 'Agent')) dispatches.add(call);
  }
  // The vault-family calls, whose chips read the pending-ask fact: a flip
  // re-folds the turns naming one of these and no others.
  const vaultCalls = new Set<string>();
  for (const [call, name] of merged.names) {
    if (name.startsWith('mcp__forge__vault__')) vaultCalls.add(call);
  }
  if (settled.size === 0 && dispatches.size === 0 && vaultCalls.size === 0) return NO_FACTS;
  return { settled, drawn, dispatches, vaultAskPending: false, vaultCalls };
}

/** One question the assistant asked, with what was answered. */
export interface AnsweredQuestion {
  question: string;
  /** Whether the reader answered it; a question the turn closed on wears the mark. */
  state: 'answered' | 'unanswered';
  picked_labels: string[];
  typed_note: string | null;
}

/** One call, as a row of the turn's work. */
export interface CallLeaf {
  /**
   * The fold's own name for the row.
   *
   * **The wire's `tool_use` id, or the frame and block it arrived in where the
   * wire gave none.** The fold computes it at the call (the way it names every
   * row), because a view that fell back to the id alone would key two id-less
   * calls of one family to an empty string - a duplicate key, which stops the
   * whole turn drawing at mount.
   */
  key: string;
  leaf: ToolLeaf;
}

/** How loudly a notice reads. */
export type NoticeSeverity = 'info' | 'warning' | 'error';

/**
 * A line the conversation carries that nobody typed.
 *
 * The envelope's own kind (`gotify`, `cron`, `slack`, `peer`, `thread`) is not
 * a field here: nothing draws it, and the text already names where the line
 * came from - an app, a workspace, an agent - so carrying it would be data
 * waiting for a renderer rather than data a view reads.
 */
export interface Notice {
  severity: NoticeSeverity;
  text: string;
  /**
   * A right-floated tag: the retry line's attempt of how many the CLI is on.
   * A folded ending's status word ("completed", "failed", "stopped") is drawn
   * by its own branch rather than this field, so a retry and an ending can
   * never borrow each other's chip.
   */
  chip?: string;
  /** A quieter tail under the line, which the retry line's delay rides in. */
  sub?: string;
  /**
   * The visible mark a row wears for its wire type: always on a provisional
   * row, so a frame with no designed face is told apart from an integrated
   * one on sight rather than by colour (the maintainer, 2026-10-26), and on a designed
   * marker row where the type is what the row names.
   */
  mark?: string;
  /**
   * The frame's own fields, labelled for a reader, as the open body draws
   * them. Set on a provisional row or a marker row: JSON under the open was
   * the first cut's shape, and a reader asked for the facts instead (the maintainer,
   * 2026-10-28).
   */
  fields?: NoticeField[];
  /**
   * **A plain carrier whose text is a body, not a one-line summary.** The
   * orphan skill-body fallback draws as a plain notice, but its text is the
   * whole skill body and keeps its breaks - the one plain shape allowed
   * `pre-line` (the maintainer's ruling, 2026-12-04). Edges are still
   * trimmed, so the marker cannot draw an empty line box.
   */
  multiline?: boolean;
  /**
   * **The whole of what the row reports, where the text is too big to be a
   * line.** A sub-agent's ending carries its final answer - a report of
   * headings, tables and fences, measured at 16KB in session 286e7797 - and
   * drawn as a plain notice it was that many pages of raw markdown mid-
   * conversation (#3206). The row's line says which agent finished and how;
   * the body renders the report as markdown behind the fold, so nothing is
   * dropped and the wall is never drawn.
   */
  body?: string;
  /**
   * The transcript's generated label for a sub-agent ending
   * ("Agent "Judge #3202 round 2" finished"). Only the saved transcript
   * carries it; the live frame's summary is the report itself, and the row
   * then names the agent from its card (see `agent`).
   */
  label?: string | null;
  /** The task's status word, which a folded ending draws as its chip. */
  status?: string | null;
  /**
   * The dispatch's `tool_use` id, which joins the row to the sub-agent card
   * the agents strip reads: the card names the agent and carries its tokens
   * and duration, so the ending row and the strip can never disagree about
   * which agent finished or what it spent.
   */
  agent?: string | null;
  /**
   * The frame or block exactly as it arrived, behind its own control inside
   * the open body. Set on a provisional row or a marker row, whose whole
   * point is that the payload itself stays reachable (rule 25).
   */
  raw?: string;
}

/** One labelled fact under a provisional row's open. */
export interface NoticeField {
  label: string;
  value: string;
}

/**
 * Which row a peer card draws as: a message's direction, a failure, or the
 * verb whose answer the row holds.
 *
 * **Direction is carried by the words, and the mark reinforces them.** The
 * rows share one list, so the row's own word is what says which way a message
 * went; a verb's card says what it is by its title rather than by a direction
 * at all.
 */
export type PeerRow = 'sent' | 'arrived' | 'failed' | 'whoami' | 'list';

/**
 * The reader's own SEAT, which is the slot the page is drawing: the label is
 * part of it, because a thread and its own orchestrator are two seats of one
 * project.
 *
 * The org is what a counterparty's tag is compared against; the whole slot is
 * what tells a row whether it is the seat being read.
 */
export interface Self {
  org: string;
  project: string;
  label: string;
}

/** Where this session sits, as `agents__whoami` answers it. */
export interface SeatFacts {
  org: string;
  project: string;
  label: string;
  path: string;
  status: string;
}

/** One seat a `list` row opens onto. */
export interface SeatRow {
  /** The org the seat's project belongs to, which is part of its address. */
  org: string;
  label: string;
  project: string;
  /** The one clause that says what the seat is for. */
  what: string;
  /** The thread's own activity; empty for a project's own agent, which has none. */
  liveness: string;
}

/** One peer message or verb card, as the envelope it arrived in or the call that produced it. */
export interface PeerCard {
  /**
   * The wire's own id: the envelope's `m-…`, or the `tool_use` id of the call
   * that produced the card. It is what a view names the group by, so a handle
   * never has to be derived from a name two messages can share.
   */
  id: string;
  /**
   * The name the LIST keys this row by, where the wire's id can repeat.
   *
   * A `tool_use` id an engine reuses names two cards, and an envelope id can
   * repeat across a replay - while a turn's units are keyed by their first
   * row's name, so two same-named cards split by prose would throw before
   * either drew. The fold records the frame and block the card arrived in
   * beside the id here; a card built outside a turn's rows leaves it off and
   * `id` is the name.
   */
  key?: string;
  /** The row it draws as. */
  row: PeerRow;
  /**
   * Who the row is about: the counterparty's seat for a message, and the
   * verb's own word (`whoami`, `list`) for a card that answers one.
   */
  peer: string;
  /** The message itself, or a failure's reason; empty for the verb cards. */
  body: string;
  /** The counterparty's org, shown only when it is not the reader's own. */
  org: string | null;
  /**
   * What became of the call: a send with no result yet is still out, one whose
   * result came back in error did not arrive, and an envelope that arrived is
   * done.
   */
  status: CallStatus;
  /**
   * A send's own answer, which the row opens onto: the id the server returned
   * and the seat it went to.
   */
  ack: string | null;
  /** What a `whoami` row opens onto, when its answer has arrived and parsed. */
  seat: SeatFacts | null;
  /** What a `list` row opens onto, one row per reachable seat. */
  seats: SeatRow[];
  /**
   * The provider continuation state the assistant message before this call
   * carried, absent for every card nothing preceded.
   *
   * A call drawn as a card is still the call a `redacted_thinking` block
   * continues, so the block anchors here the same way it anchors to a call
   * row, with the block itself behind the card's raw control (rule 25).
   */
  providerState?: ProviderState;
}

/** One thing the model thought, as a row of the work. */
export interface ThoughtLeaf {
  /** The frame and block it came from, which is what the row is keyed by. */
  key: string;
  text: string;
}

/**
 * One message forge's own machinery dispatched - a chase nudge, a browser
 * warning, a kick - as a row of the work.
 *
 * It is not the reader's row: nobody typed it, so it never wears `.mine` and
 * its mark is the board's own - one drawing for every automated nudge, board
 * and browser alike.
 */
export interface NudgeLeaf {
  /** The frame and block it came from, which is what the row is keyed by. */
  key: string;
  text: string;
}

/**
 * The handoff's own prompt, as the transcript carries it: the procedure that
 * opens the judgment turn in the session handing over, or the brief that opens
 * the successor's.
 *
 * It is the machinery's words, not the reader's, but it is the turn's own
 * opening rather than a passing nudge - so it wears its own mark and holds
 * the whole procedure behind its open.
 */
export interface ProcedureLeaf {
  /** The frame and block it came from, which is what the row is keyed by. */
  key: string;
  text: string;
  /** The successor's brief opens itself; the judgment prompt stays folded. */
  open?: boolean;
}

/**
 * One hook run as the work's rows hold it: a row of its own, or a run inside a
 * session start's row.
 */
export interface HookLeaf {
  /** The run's own id, or the frame it arrived on where the wire gave none. */
  key: string;
  run: HookRun;
}

/**
 * A session start's hooks, as one row of the work.
 *
 * The event fires a burst of hooks at once - eleven is what a fresh session
 * opened on - and one row per hook buried the first of the turn's work under
 * them (the maintainer, 2026-10-24). The firing is the row: it carries every run, and the
 * reader opens it onto the hooks that said anything.
 */
export interface HookGroupLeaf {
  /** The first run's key, which is what the row is keyed by. */
  key: string;
  /** The event the firing was for, e.g. `SessionStart`. */
  event: string;
  /** Every run the firing carried, in the order they arrived. */
  runs: HookLeaf[];
}

/**
 * What one stop of a turn's hooks did.
 *
 * **The frame carries no per-hook run**, only the commands and how many errors
 * the batch reported - and the errors name no hook - so the batch holds the
 * counts and the lists rather than folding them onto runs. It arrives once the
 * batch has settled.
 *
 * **Where it draws depends on what it carries.** A batch carrying output, an
 * error, additional context or a prevented continuation is a row of the turn's
 * work, where it fired; a silent one is counted by the turn's one
 * {@link HookFootLeaf} chip, at the point its first silent stop fired. Both
 * shapes are this leaf, so the two surfaces read one set of fields.
 */
export interface HookBatchLeaf {
  /** The frame the batch arrived on, which is what the row is keyed by. */
  key: string;
  actions: number;
  infos: HookInfo[];
  /** The errors the CLI reported against the batch, which name no hook. */
  errors: string[];
  /** Whether any hook in the batch printed something (wire `hasOutput`). */
  hasOutput: boolean;
  /** What the batch added to the session's context, from the wire's
   * `hookAdditionalContext` - a hook's way of saying something to the model. */
  additionalContext: string[];
  /** Whether any hook held the turn open (wire `preventedContinuation`). */
  preventedContinuation: boolean;
}

/**
 * A turn's silent hook batches, as one row where the turn's first silent stop
 * fired.
 *
 * **The batch still draws; the row it costs changes.** Every stop runs the
 * same few silent hooks (issue #3054: three, on every stop), and one full
 * disclosure row per stop buried the turn's own work in a long session. A
 * silent batch is counted here and listed whole behind the chip, so nothing
 * is hidden (rule 25) and a reader who cares can still see every command and
 * its duration. A batch that carries anything is not silent and keeps its own
 * row where it fired.
 */
export interface HookFootLeaf {
  /** The first silent batch's key, which is what the row is keyed by. */
  key: string;
  /** Every silent batch the turn ran, in arrival order. */
  batches: HookBatchLeaf[];
  /** The hooks they counted, summed - what the closed chip says. */
  actions: number;
}

/** The strings of a wire list, dropping anything that is not one. */
function stringsOf(value: unknown): string[] {
  return (Array.isArray(value) ? value : []).filter(
    (held): held is string => typeof held === 'string',
  );
}

/**
 * A `stop_hook_summary` frame as the row shape both folds draw it.
 *
 * **The wire's own names, not the Rust fields they stand for**: the message
 * renames them on the way out (`hookCount`, `hookInfos`, `hookErrors`,
 * `hookAdditionalContext`, `hasOutput`, `preventedContinuation`), so a read of
 * `actions`/`hook_infos` is always undefined and a row reading them has never
 * drawn on a real session. One parser for the session's fold and a dispatch's
 * timeline, so the two cannot drift on what a batch is.
 */
export function hookBatchOf(frame: unknown, key: string): HookBatchLeaf {
  const held = obj(frame);
  const count = held['hookCount'];
  const infos = Array.isArray(held['hookInfos']) ? held['hookInfos'] : [];
  return {
    key,
    actions: typeof count === 'number' ? count : 0,
    infos: infos.map((info) => {
      const took = obj(info)['durationMs'];
      return {
        command: str(info, 'command') ?? '',
        ...(typeof took === 'number' ? { durationMs: took } : {}),
      };
    }),
    // The errors name no hook, so they are carried beside the hook rows
    // rather than against one of them.
    errors: stringsOf(held['hookErrors']),
    hasOutput: held['hasOutput'] === true,
    additionalContext: stringsOf(held['hookAdditionalContext']),
    preventedContinuation: held['preventedContinuation'] === true,
  };
}

/**
 * Whether a batch carries anything a reader is owed without opening it.
 *
 * **Silent is the everyday case**: the reported seat's every stop ran the same
 * three hooks with no output, no errors and no context (#3054). A batch that
 * reports any of the four keeps its own row; the rest go into the turn's one
 * chip, at the point its first silent stop fired.
 */
export function carryingBatch(batch: HookBatchLeaf): boolean {
  return (
    batch.errors.length > 0 ||
    batch.hasOutput ||
    batch.additionalContext.length > 0 ||
    batch.preventedContinuation
  );
}

/** Whether a batch has anything to draw behind its open. */
export function batchHasBody(batch: HookBatchLeaf): boolean {
  return (
    batch.infos.length > 0 ||
    batch.errors.length > 0 ||
    batch.additionalContext.length > 0 ||
    batch.hasOutput ||
    batch.preventedContinuation
  );
}

/**
 * One row of a turn's work, in the order it arrived.
 *
 * Every row a stretch draws - a call, a peer card, a thought, a hook run, a
 * delivery - is one of these, and the list never reorders: a row that arrived
 * stays where it landed, so the fold's item sequence IS the drawn order.
 */
export type WorkRow =
  | ({ tag: 'call' } & CallLeaf)
  | { tag: 'card'; card: PeerCard }
  | ({ tag: 'thought' } & ThoughtLeaf)
  | ({ tag: 'hook' } & HookLeaf)
  | ({ tag: 'hookgroup' } & HookGroupLeaf)
  | ({ tag: 'hookbatch' } & HookBatchLeaf)
  | ({ tag: 'hookfoot' } & HookFootLeaf)
  | ({ tag: 'inbound' } & InboundLeaf)
  | ({ tag: 'nudge' } & NudgeLeaf)
  | ({ tag: 'procedure' } & ProcedureLeaf);

/** What names a row for the list: its own key, or a card's below its prefix. */
export function rowKey(row: WorkRow): string {
  return row.tag === 'card' ? `p-${row.card.key ?? row.card.id}` : row.key;
}

/**
 * The names a list keys its rows by, each one unique.
 *
 * **A repeated name is a blank turn.** Svelte's keyed each throws
 * `each_key_duplicate` on two rows sharing a key, and the thrown update leaves
 * everything in that list undrawn. The fold names calls and cards by the
 * occurrence they arrived in, so a repeat should not reach here - but a row
 * kind that names itself by a wire id could, so the list takes the name it is
 * given and gives a repeat an ordinal: the first keeps its name, and a second
 * carrying it draws beside it.
 */
export function rowKeys(rows: readonly WorkRow[]): string[] {
  const seen = new Map<string, number>();
  return rows.map((row) => {
    const name = rowKey(row);
    const at = seen.get(name) ?? 0;
    seen.set(name, at + 1);
    return at === 0 ? name : `${name}#${at}`;
  });
}

/** What one turn's hooks did. */
export interface HookInfo {
  command: string;
  durationMs?: number;
}

/**
 * One hook's own run, as the frames that reported it fold together.
 *
 * The three subtypes are one run rather than three events: a start names the
 * hook, a progress carries what it has printed so far, and a response settles
 * it with the outcome and the code it exited on.
 *
 * `body` is held apart from the head because a hook's output is long and
 * secondary - a session-start hook prints the boilerplate it injects into the
 * session - so the row collapses it rather than drawing it.
 */
export interface HookRun {
  /** The hook the CLI matched, e.g. `SessionStart:startup`. */
  name: string;
  /** The event that fired it, and only where the name does not already say it. */
  event: string | null;
  /**
   * Whether it failed: the outcome the response reports, or the code it exited
   * on where an outcome is absent. A cancelled or timed-out run never exits, so
   * the outcome is the whole of what says it did not succeed.
   */
  failed: boolean;
  /**
   * Whether the run's response has landed.
   *
   * Inside a session start's row, a settled run that printed nothing draws no
   * line; one still running keeps its line even silent, because the work is
   * under way and its name is all it has to say yet. A run with a row of its
   * own draws either way.
   */
  settled: boolean;
  /**
   * What the run printed, whole rather than clipped, and null where it printed
   * nothing - as whole as `hookRun` can make it, which is not as much as it
   * sounds: see the inference that doc records.
   */
  body: string | null;
}

/**
 * What a settled turn did: its clock, its API time, and the tokens and cost
 * the CLI reported. Every field is what the frame carried, and an absent one
 * draws as a dash rather than as a zero.
 */
export interface TurnInfo {
  /**
   * Whether the turn is still running: what the row's mark says and why its
   * settle-only figures draw absent. A record folded from the frames while
   * the turn runs carries it; one built from the Result frame never does.
   */
  running: boolean;
  /**
   * Whether the turn failed, which is what its own row leads with.
   *
   * The mark follows the turn: an interrupted turn draws the failure mark, and
   * the failure line under it carries the words. Two signals disagreeing on one
   * row - a check above "Turn failed" - is the defect this row was filed about.
   */
  failed: boolean;
  duration_ms: number | null;
  api_ms: number | null;
  ended_at_utc: string | null;
  model: string | null;
  thinking_tokens: number | null;
  input_tokens: number | null;
  output_tokens: number | null;
  cache_read_tokens: number | null;
  cache_written_tokens: number | null;
  session_cost_usd: number | null;
}

/**
 * One thing the reader attached to a turn, as the wire describes it.
 *
 * The wire carries no name: a pasted image is a mime type and a base64
 * payload, and a document the same. So the row draws the mime it does have,
 * with the size the payload's own length states - or the size a turn read off
 * the transcript carries in place of the payload.
 */
export interface AttachedFile {
  /** The block's own kind, which the row falls back to when there is no mime. */
  kind: string;
  mime: string | null;
  bytes: number | null;
  /**
   * An image's base64 payload, which the row opens onto as the picture it
   * draws - the same click-to-expand shape a tool result's image draws.
   *
   * `null` for anything else: a document's row opens onto nothing, so its
   * payload never rides, and an image the wire sent as a URL or a read turn's
   * measured row carries none to draw.
   */
  data: string | null;
}

/**
 * One thing a view draws, in the order the conversation produced it.
 *
 * `key` is the unit's identity in that list, and it exists because a live turn
 * is re-folded whole on every frame: a unit can land ABOVE others already
 * drawn, and a list keyed by position remounts everything below it, closing
 * whatever the reader had open. Keyed by this, the row is moved.
 */
export type Unit =
  /**
   * A turn the user wrote, with whatever they attached to it.
   *
   * `note` is what a drained prompt carries, written where the client released
   * it: the wait it spent in the pile and the word "sent". Client-side only -
   * the wire has no such field, and the row loses it when a page's own copy of
   * the message replaces it.
   */
  | { kind: 'user'; key: string; text: string; files: AttachedFile[]; note?: string }
  /** Prose the assistant wrote. */
  | { kind: 'text'; key: string; text: string }
  /**
   * A stretch of work: every call, message, thought, hook run and delivery on
   * its own row, in the order it arrived.
   *
   * **The rows never reorder.** An item lands where it arrived and stays
   * there, so the list reads as the turn happened and the order derives from
   * the item sequence - a page re-read from the transcript draws what the
   * live one drew.
   */
  | { kind: 'leaves'; key: string; rows: WorkRow[] }
  | { kind: 'question'; key: string; asked: AnsweredQuestion[] }
  | { kind: 'notice'; key: string; notice: Notice }
  /**
   * A skill the CLI loaded into the conversation.
   *
   * Its body arrives as the reader's own user frame, which nobody typed; the
   * row names the skill and holds the whole body, so the skill stays readable
   * without wearing an attribution it never had.
   */
  | { kind: 'skill'; key: string; name: string; body: string }
  /**
   * Where the conversation was cut and the transcript replaced.
   *
   * The wire carries it as a `system` frame of its own subtype, and the fold
   * had no arm for it - so the frame that records the boundary drew nothing,
   * which is a frame dropped rather than a shape chosen. Its metadata carries
   * the trigger and the counts either side of the cut; `summary` is the
   * continuation prompt the CLI sends after it, which is what the row opens
   * onto, and it is null where that prompt never arrived.
   */
  | {
      kind: 'compaction';
      key: string;
      trigger: string | null;
      preTokens: number | null;
      postTokens: number | null;
      summary: string | null;
    }
  /** What a settled turn did, under the work it did it with. */
  | { kind: 'report'; key: string; info: TurnInfo };

/** Whether a call is a question the assistant asked. */
function isQuestion(name: string): boolean {
  return name.toLowerCase() === 'askuserquestion';
}

/** A string field of a JSON value. */
function str(value: unknown, key: string): string | null {
  const held = (value as Record<string, unknown> | null)?.[key];
  return typeof held === 'string' ? held : null;
}

/** The CLI's development kind as a reader says it; an unknown kind as itself. */
function devIntentLabel(kind: string): string {
  switch (kind) {
    case 'ios_app':
      return 'iOS app';
    case 'android_app':
      return 'Android app';
    default:
      return kind;
  }
}

/** One block's own JSON, when it is an object. */
function obj(value: unknown): Record<string, unknown> {
  return (value ?? {}) as Record<string, unknown>;
}

/**
 * A row for a frame or block this build draws but has no face for.
 *
 * **Visible on purpose** (rule 25, the maintainer 2026-10-26): the mark names the
 * wire's own type and the frame's fields sit labelled behind the row's
 * open, so the gap draws itself rather than reading as a frame that never
 * arrived - and the frame itself stays one control further in (the maintainer,
 * 2026-10-28).
 */
function provisional(
  mark: string,
  severity: NoticeSeverity,
  text: string,
  raw: unknown,
  fields: NoticeField[] = [],
): Notice {
  return { ...marker(mark, text, raw, fields), severity };
}

/**
 * A designed marker row: a block this build HAS a face for, drawn collapsed
 * with its payload behind the open. It shares the provisional row's visible
 * mark and raw-body mechanics so the payload stays reachable (rule 25), but
 * it is deliberately not built through [`provisional`]: that constructor's
 * contract is a frame with no face yet, and a badge or tone added for the
 * provisional case must not land on this deliberate row.
 */
function marker(mark: string, text: string, raw: unknown, fields: NoticeField[] = []): Notice {
  return {
    severity: 'info',
    text,
    mark,
    // A caller that already holds the serialised payload passes the string;
    // anything else is serialised here, once.
    raw: typeof raw === 'string' ? raw : (JSON.stringify(raw) ?? ''),
    ...(fields.length === 0 ? {} : { fields }),
  };
}

/**
 * The deliberate marker row a continuation block draws when it finds no call
 * to anchor to: the block's own words, its wire type as the chip, and the
 * payload behind the open (rule 25). Exported so a sub-agent's expansion
 * draws the same row rather than a refusal line.
 */
export function providerStateMarker(text: string, raw: string): Notice {
  return marker('redacted_thinking', text, raw);
}

/**
 * A `redacted_thinking` block as the provider state a call's row carries.
 *
 * OpenRouter rides its deferred-tools state in the block's `data` behind its
 * own prefix; any other payload of the type is the API's encrypted reasoning.
 * Both anchor to the call the same way, so only the words differ.
 */
export function providerStateOf(block: Block): ProviderState {
  const data = typeof block.data === 'string' ? block.data : '';
  return {
    text: data.startsWith('openrouter-deferred-tools.')
      ? 'OpenRouter deferred-tools continuation state'
      : 'redacted thinking',
    raw: JSON.stringify(block) ?? '',
  };
}

/** One labelled fact, dropped when the frame carried nothing to say. */
function fact(label: string, value: string | null): NoticeField | null {
  return value === null || value === '' ? null : { label, value };
}

/** The facts that survived [`fact`], in the row's own order. */
function facts(...rows: (NoticeField | null)[]): NoticeField[] {
  return rows.filter((row): row is NoticeField => row !== null);
}

/**
 * The frame's own identity and plumbing, which the row or the seat already
 * carries: a reader deciding a face for the row's content is not helped by
 * being shown which session said it or what its uuid was.
 */
const PROVISIONAL_PLUMBING: ReadonlySet<string> = new Set([
  'type',
  'subtype',
  'uuid',
  'session_id',
  'sessionId',
  'parent_tool_use_id',
  'timestamp',
  'cwd',
]);

/** A content block's own plumbing: its type is the row's mark. */
const BLOCK_PLUMBING: ReadonlySet<string> = new Set(['type']);

/**
 * A frame or block this build has no schema for, flattened into labelled
 * facts: what a reader gets instead of the payload's raw JSON.
 *
 * Dotted labels keep a nested object readable without pretending the build
 * knows what it means (`widget.name`), and a list or a deeply nested value
 * stays one compact value - it has no labels to split into.
 */
function payloadFacts(payload: unknown, skip: ReadonlySet<string>): NoticeField[] {
  const rows: NoticeField[] = [];
  const walk = (value: unknown, prefix: string, depth: number) => {
    if (value === null || value === undefined) return;
    if (typeof value === 'object' && !Array.isArray(value) && depth < 3) {
      for (const [key, child] of Object.entries(value as Record<string, unknown>)) {
        if (prefix === '' && skip.has(key)) continue;
        walk(child, prefix === '' ? key : `${prefix}.${key}`, depth + 1);
      }
      return;
    }
    rows.push({ label: words(prefix), value: brief(value) });
  };
  walk(payload, '', 0);
  return rows;
}

/** A wire field's name as words: `durationMs` reads as `duration ms`. */
function words(field: string): string {
  return field
    .replace(/([a-z0-9])([A-Z])/g, '$1 $2')
    .replace(/[_-]+/g, ' ')
    .toLowerCase();
}

/** One value as a reader reads it: text as itself, anything else compact. */
function brief(value: unknown): string {
  if (typeof value === 'string') return value;
  if (value === null) return 'null';
  if (typeof value === 'number' || typeof value === 'boolean') return String(value);
  return JSON.stringify(value) ?? '';
}

/**
 * The `system` subtypes whose row is another row's, or which are plumbing.
 *
 * The task lifecycle lands on the call it belongs to (the pass above reads
 * it), the background-task and command lists feed their own surfaces, the
 * handshake is not content, and a hook run draws from its attachment row.
 * **The transcript read filters the same list** (its own
 * `SYSTEM_ROWS_DRAWN_ELSEWHERE`), because the read and the live path are one
 * obligation - a subtype added here belongs there, and the other way round.
 *
 * **`task_notification` is the one the lists divide on, and the division is
 * the carriers'.** A transcript never holds the frame - the CLI persists the
 * same event as a user notice row, which the read draws - so the read's list
 * still names it. The live wire sends the frame and no user row at all, so
 * the live fold draws the notice itself (the arm below); leaving it in this
 * set would silence the only carrier the live path has.
 */
const SYSTEM_DRAWN_ELSEWHERE: ReadonlySet<string> = new Set([
  'task_started',
  'task_updated',
  'background_tasks_changed',
  'commands_changed',
  'init',
  'status',
  'thinking_tokens',
  'hook_started',
  'hook_progress',
  'hook_response',
]);

/**
 * The frame a page carries, as the fields this fold reads.
 *
 * Every read is tolerant on purpose: a frame is the CLI's own message and a
 * fold that threw on a shape it did not expect would take the whole
 * conversation with it.
 */
interface Frame {
  type?: unknown;
  subtype?: unknown;
  uuid?: unknown;
  /** The schedule a fired prompt's row came from, as the read and the live frame carry it. */
  cron?: unknown;
  compact_metadata?: unknown;
  parent_tool_use_id?: unknown;
  hookCount?: unknown;
  hookInfos?: unknown;
  hookErrors?: unknown;
  hookAdditionalContext?: unknown;
  hasOutput?: unknown;
  preventedContinuation?: unknown;
  /** The run three frames report on: a start, its progress, and its response. */
  hook_id?: unknown;
  hook_name?: unknown;
  hook_event?: unknown;
  outcome?: unknown;
  exit_code?: unknown;
  /** `NoticeSeverity`, on the core's own line about a command. */
  severity?: unknown;
  output?: unknown;
  stdout?: unknown;
  stderr?: unknown;
  task_id?: unknown;
  /** The Workflow tool's phase and agent snapshot, on its `task_progress` tick. */
  workflow_progress?: unknown;
  tool_use_id?: unknown;
  is_backgrounded?: unknown;
  patch?: unknown;
  summary?: unknown;
  status?: unknown;
  estimated_tokens_delta?: unknown;
  /** The CLI's retry report: which attempt, of how many, after what, waiting how long. */
  attempt?: unknown;
  max_retries?: unknown;
  retry_delay_ms?: unknown;
  error_status?: unknown;
  /** `system/api_error`'s own attempt and wait, in the CLI's spelling. */
  retryAttempt?: unknown;
  maxRetries?: unknown;
  retryInMs?: unknown;
  /** `system/informational`'s body and level. */
  level?: unknown;
  content?: unknown;
  /** `system/memory_recall`'s memories, and `system/local_command`'s usage. */
  memories?: unknown;
  contextUsage?: unknown;
  usageReport?: unknown;
  /** `system/local_command`'s modern name carrier: `{command, args}`. */
  commandRun?: unknown;
  /** `system/model_consent_fallback`'s evidence that the decline rewrote the default. */
  persisted_as_default?: unknown;
  /** `system/vcs_state_changed`: what moved. */
  kind?: unknown;
  /**
   * The branch on both repository frames: the one a mutation landed on, or
   * the one a published change went up from.
   */
  branch?: unknown;
  /** `system/code_change_published`: the change that went up for review. */
  provider?: unknown;
  action?: unknown;
  repo?: unknown;
  identifier?: unknown;
  url?: unknown;
  /** `system/notification`'s body, kind and delivery priority. */
  text?: unknown;
  priority?: unknown;
  /** `system/permission_denied`'s refused tool. */
  tool_name?: unknown;
  /** The snapshot a `rate_limit_event` carries: status, window type, reset, overage. */
  rate_limit_info?: unknown;
  duration_ms?: unknown;
  duration_api_ms?: unknown;
  total_cost_usd?: unknown;
  is_error?: unknown;
  errors?: unknown;
  terminal_reason?: unknown;
  /** The string `Message::Error` carries, which is the CLI's own words for it. */
  error?: unknown;
  usage?: unknown;
  tool_use_result?: unknown;
  /** The CLI's own mark that a user frame is the harness talking, not the reader (#1543). */
  isSynthetic?: unknown;
  /**
   * The same mark in the live wire's spelling, where the read path's
   * re-synthesized frame says `isSynthetic`; a claim reading only that one
   * misses the live frame.
   */
  isMeta?: unknown;
  state?: unknown;
  timestamp?: unknown;
  message?: {
    id?: unknown;
    content?: unknown;
    model?: unknown;
    stop_reason?: unknown;
    usage?: unknown;
  };
}

/**
 * The prefix forge's own machinery mints its prompts under
 * (`next_forged_prompt_id` in `crates/forge-sdk/src/request_id.rs`).
 *
 * **The id is the only fact about the sender the CLI carries into the
 * transcript** - as a row's `uuid`, or the `source_uuid` of its queued
 * attachment - so it is what lets a reloaded row draw as the machinery's own
 * rather than as the reader's words. The mint pins the same string on the
 * other side; renaming one redraws every nudge as the reader's own.
 */
const NUDGE_ID_PREFIX = 'forge_nudge_';

/** Whether `id` is one forge's own machinery minted for its own prose. */
function isNudgeId(id: string | null): boolean {
  return id !== null && id.startsWith(NUDGE_ID_PREFIX);
}

/**
 * The longer prefix the handoff procedure's prompts are minted under
 * (`next_handoff_prompt_id` in `crates/forge-sdk/src/request_id.rs`): the
 * judgment prompt and the successor's brief.
 *
 * **Under the machinery's prefix, not outside it.** Every check that tells the
 * machinery's words from the reader's keeps answering the same way; this
 * segment only picks the handoff's procedure prompts out of the machinery's
 * own, so a client that does not know it still draws them as the machinery's
 * own.
 */
const PROCEDURE_ID_PREFIX = 'forge_nudge_handoff_';

/** Whether `id` is one of the handoff procedure's own prompts. */
function isProcedureId(id: string | null): boolean {
  return id !== null && id.startsWith(PROCEDURE_ID_PREFIX);
}

/**
 * The prompt id a row was written under: the block's own `source_uuid` where
 * the prompt reached the transcript as a queued attachment (the row's `uuid`
 * there is the CLI's own), the frame's `uuid` otherwise.
 */
function promptIdOf(frame: Frame, block: Block): string | null {
  const carried = block.source_uuid;
  if (typeof carried === 'string' && carried !== '') return carried;
  return typeof frame.uuid === 'string' && frame.uuid !== '' ? frame.uuid : null;
}

/** What follows `marker`, or `null` when the text does not carry it. */
function after(text: string, marker: string): string | null {
  const at = text.indexOf(marker);
  return at === -1 ? null : text.slice(at + marker.length);
}

/**
 * What a base64 payload stands for, which is what an attachment weighed.
 *
 * Four characters carry three bytes, and the padding is not a byte: a row that
 * printed the encoded length would overstate every image it drew.
 */
function payloadBytes(data: unknown): number | null {
  if (typeof data !== 'string' || data === '') return null;
  const padding = data.endsWith('==') ? 2 : data.endsWith('=') ? 1 : 0;
  return Math.floor((data.length * 3) / 4) - padding;
}

/**
 * The size a read turn measured for an attachment it did not send.
 *
 * A turn read off the transcript carries the mime and this figure rather than
 * the payload, which nothing on the page draws.
 */
function measuredBytes(block: Block): number | null {
  const held = block.forge_bytes;
  return typeof held === 'number' && Number.isFinite(held) ? held : null;
}

/** One block as the row an attachment draws, or `null` for anything else. */
function attachedFile(block: Block): AttachedFile | null {
  if (block.type !== 'image' && block.type !== 'document') return null;
  // Both kinds nest their mime and their bytes under `source`, the shape a
  // tool result's image is read in too. Bytes come from the payload where it
  // rides, or the size a read turn measured in its place.
  const source = obj(block.source);
  const data = str(source, 'data');
  return {
    kind: block.type,
    mime: str(source, 'media_type'),
    bytes: payloadBytes(source['data']) ?? measuredBytes(block),
    // Only an image's row opens onto a picture. A document's payload never
    // rides the wire, and a stray one would only weigh the unit down.
    data: block.type === 'image' && data !== null && data !== '' ? data : null,
  };
}

/** The attachments a frame's content carries, in the order it carries them. */
function attachmentsOf(content: readonly unknown[]): AttachedFile[] {
  const out: AttachedFile[] = [];
  for (const block of blocksOf(content)) {
    const file = attachedFile(block);
    if (file !== null) {
      out.push(file);
      continue;
    }
    if (block.type !== 'queued_command' || !Array.isArray(block.prompt)) continue;
    // A queued prompt's attachment rides inside its `prompt` array, and the
    // same row a typed turn's attachment draws draws it.
    for (const inner of blocksOf(block.prompt)) {
      const queued = attachedFile(inner);
      if (queued !== null) out.push(queued);
    }
  }
  return out;
}

/**
 * The note a drained row carries, written by the client when it released the
 * row - the wait it spent in the pile and the word "sent". No wire frame has
 * this field: it is the client's own, and it goes when a page's copy of the
 * message replaces the row.
 */
function noteOf(frame: Frame): string | undefined {
  const note = (frame as { forge_note?: unknown }).forge_note;
  return typeof note === 'string' && note !== '' ? note : undefined;
}

/**
 * The words a `queued_command` block carries: a plain string for a typed
 * prompt, or a content-block array for a multi-modal one, where only the text
 * blocks are what the reader typed. An image or document is not words: the
 * attachment row draws it from the block itself. Every other block draws as a
 * `[type]` placeholder so the row shows something rather than a blank.
 *
 * A port of `queued_command_text` in forge-server's transcript fold.
 */
function queuedText(prompt: unknown): string {
  if (typeof prompt === 'string') return prompt;
  if (!Array.isArray(prompt)) {
    const raw = JSON.stringify(prompt);
    return raw === undefined ? '[unrenderable]' : raw;
  }
  return prompt
    .map((block) => {
      const type = str(block, 'type');
      if (type === 'text') return str(block, 'text');
      if (type === 'image' || type === 'document') return null;
      return type === null ? null : `[${type}]`;
    })
    .filter((part): part is string => part !== null)
    .join('\n');
}

/**
 * Whether a user frame is the CLI telling the MODEL that a skill was already
 * loaded: `Skill /unslop was loaded earlier (see the invoked-skills reminder
 * above); this is a NEW invocation...`.
 *
 * Nobody typed it, so it is a line the conversation carries rather than a turn
 * the reader took. Matched on the CLI's own sentence: the frame is also marked
 * synthetic, but the reminder has its own decided treatment and the sentence is
 * what names which reminder this is.
 */
function isSkillReminder(text: string): boolean {
  return text.startsWith('Skill /') && text.includes('was loaded earlier');
}

/**
 * A skill's body, which the CLI injects as the reader's own user frame.
 *
 * The frame is one text block: a plumbing line naming the skill's directory,
 * then the skill's markdown, so the row is built from that line - its name read
 * off the path and the line itself dropped from the body.
 *
 * **Not every body carries the line** (#1543): the frame reaches the fold
 * marked `isSynthetic` either way, which is what the fold trusts when this
 * recognizer finds nothing.
 */
export function skillBody(text: string): { name: string; body: string } | null {
  const [firstLine, ...rest] = text.split('\n');
  if (firstLine === undefined || !firstLine.startsWith('Base directory for this skill:')) {
    return null;
  }
  const parts = firstLine.slice('Base directory for this skill:'.length).trim().split('/');
  // A plugin-cached skill's path ends in its version, so the name is the last
  // segment that is not one: `.../ui-ux-pro-max/2.13.0` is `ui-ux-pro-max`.
  const name = parts.reverse().find((part) => part !== '' && !/^\d/.test(part)) ?? 'skill';
  return { name, body: rest.join('\n').trim() };
}

/**
 * A slash command's expanded prompt, which arrives as the reader's own user
 * frame: ``The user has invoked `/<name>`: <the command's words>``.
 *
 * **The mark alone is not the body.** The CLI stamps other harness frames
 * `isMeta` too - a skill reminder, an image's caption, "Continue from where
 * you left off." - so a marked frame claimed by position would swallow words
 * that are not a skill. The opening sentence is what only an expansion
 * carries, and it names the command, so the body pairs with its own call by
 * name. The mark is still required: without it the frame is the reader
 * typing the same words, which stays their turn. Both spellings are read
 * because the live wire says `isMeta` where the read path says `isSynthetic`.
 */
function commandBodyOf(frame: Frame, text: string): { name: string; body: string } | null {
  if (frame.isMeta !== true && frame.isSynthetic !== true) return null;
  const held = text.trimStart();
  const open = 'The user has invoked `';
  if (!held.startsWith(open)) return null;
  const close = held.indexOf('`', open.length);
  if (close === -1) return null;
  const name = held.slice(open.length, close).replace(/^\//, '').trim();
  return name === '' ? null : { name, body: text.trim() };
}

/**
 * Whether a frame is one of the local-command family, which the chat draws
 * nothing for.
 *
 * The four heads are the CLI's own: the caveat announcing what follows, the
 * echo of a command, and a local command's output. They are the reader's
 * typing in the LAUNCH terminal arriving as plumbing, and the view this
 * client replaced filtered the same set - so this is a decided ignore rather
 * than an accidental drop. The maintainer's ruling, 2026-10-03, after the audit measured the
 * family across every transcript: caveat 31, command echo 75, output 30, and
 * nothing else in the family.
 */
function isLocalCommand(text: string): boolean {
  const held = text.trimStart();
  return (
    held.startsWith('<local-command-caveat>') ||
    held.startsWith('<local-command-stdout>') ||
    held.startsWith('<command-name>') ||
    held.startsWith('<command-message>')
  );
}

/**
 * Whether a row's words are the CLI's interrupt marker, the row it writes
 * INSIDE the turn it ended.
 *
 * One copy for both readers - the conversation joins the row to the turn it
 * interrupted (#1323), and the fold places the reporting line around it - and
 * the same rule as `is_interrupt_marker` in the workspace's transcript fold.
 */
export function isInterruptText(text: string): boolean {
  const held = text.trimStart();
  return held.startsWith('[Request interrupted by user') && held.includes(']');
}

/**
 * The summary a task notification's envelope carries, or null for every other
 * text.
 *
 * The CLI delivers a background task's end as a user frame whose text is this
 * envelope, with no stamp and no reader behind it - so the summary draws as an
 * info line of its own and the XML never reaches the page (#1680, the maintainer's shape:
 * the summary line alone). A frame carrying no summary is not claimed here.
 */
function taskNotificationOf(text: string): string | null {
  const held = text.trim();
  if (!held.startsWith('<task-notification>')) return null;
  const open = held.indexOf('<summary>');
  const close = held.indexOf('</summary>', open + 1);
  if (open === -1 || close === -1) return null;
  const summary = held.slice(open + '<summary>'.length, close).trim();
  return summary === '' ? null : summary;
}

/**
 * Whether a frame is the CLI's nudge after a response with no visible output.
 *
 * The harness asks the MODEL to continue; nobody typed it and the view this
 * client replaced drew the raw bracket, where the page draws its own line
 * (#1858). Keyed on the opening sentence alone: a reworded tail still
 * recognizes, and a reworded head falls through to the raw draw - the frame
 * is never lost.
 */
function noOutputNudge(text: string): boolean {
  return text.trim().startsWith('[Your previous response had no visible output.');
}

/** The harness's own line about an image, or null for every other text. */
function imageNoteOf(text: string): string | null {
  const held = text.trim();
  return held.startsWith('[Image: original ') ? held : null;
}

/**
 * A skill's body carried as the skill's OWN markdown, for a body the CLI
 * injects when the Skill tool loads one.
 *
 * That carrier has no plumbing line: the frame IS the skill, opening on its
 * title heading (`# Review Loop` for `review-loop`). The name is the
 * heading, so the pairing is by that - normalized, because the two spellings
 * differ in case and separator - and the whole text is the body.
 */
export function headingNameOf(text: string): string | null {
  const firstLine = text.trimStart().split('\n')[0] ?? '';
  const match = /^#{1,6}\s+(.+)$/.exec(firstLine.trim());
  return match?.[1] ?? null;
}

/** A skill name as its words, so `review-loop` and `Review Loop` agree. */
function normalizedSkill(name: string): string {
  return name.toLowerCase().replaceAll(/[-_:]/g, ' ').replaceAll(/\s+/g, ' ').trim();
}

/**
 * Whether a `Skill` call's own input names the skill a body names.
 *
 * The spellings differ two ways: a plugin skill is `ui-ux-pro-max:ui-ux-pro-max`
 * where the path ends `ui-ux-pro-max`, and a tool-invoked body's heading is
 * `Review Loop` where the call says `review-loop`.
 */
export function namesSkill(want: string, name: string): boolean {
  if (want === name || want.endsWith(`:${name}`) || want.startsWith(`${name}:`)) return true;
  const held = normalizedSkill(want);
  const wanted = normalizedSkill(name);
  return held === wanted || held.includes(wanted) || wanted.includes(held);
}

/**
 * Whether a waiting call names the command an expansion names, exactly.
 *
 * A heading, a path and a call spell one skill three ways, which is what
 * `namesSkill` is for; a command names itself, so `/audit-claude` must not
 * ride a waiting `audit` call that merely contains its name.
 */
function namesCommand(want: string, name: string): boolean {
  return want === name || want.endsWith(`:${name}`);
}

/**
 * The continuation prompt a compaction leaves behind, which nobody typed.
 *
 * It arrives as a user frame right after the boundary frame, so the fold hands
 * it to the compaction row rather than drawing it as the reader's own turn.
 */
function isContinuation(text: string): boolean {
  return text.startsWith('This session is being continued from a previous conversation');
}

/**
 * Whether a `queued_command` block is the harness's own background-completion
 * notice, which nobody typed and which draws the summary line its text
 * carrier draws (#1680) - and itself, without a summary.
 *
 * Both signals are read, because the view this client replaced read the
 * text's own prefix where the mode is the field that says which of the three
 * kinds arrived: a page keyed on one of them drifts from the other the first
 * time either moves.
 */
function isCompletion(block: Block, words: string): boolean {
  return (
    str(block, 'commandMode') === 'task-notification' ||
    words.trimStart().startsWith('<task-notification>')
  );
}

/**
 * Whether a task-ending carrier is a row of the conversation rather than the
 * server's own ending fact: a frame uuid owns a row.
 *
 * A page forges an id-less copy of a call's ending into the turn holding the
 * call, so a per-turn fold still ends the call; the CLI's own row is the copy
 * that draws, and both drawing is one ending told twice (#2496).
 */
function endingOwnsARow(frame: Frame): boolean {
  return typeof frame.uuid === 'string' && frame.uuid !== '';
}

/**
 * The whole envelope a task ending carries, or `null` - the only identity the
 * id-less forged copy has, since `queuedWords` answers none for a completion.
 * The envelope rather than the summary, because two tasks can end with the
 * same words.
 */
export function completionText(message: unknown): string | null {
  const content = (message as { message?: { content?: unknown } } | null)?.message?.content;
  for (const block of blocksOf(content)) {
    if (block.type !== 'queued_command') continue;
    const words = queuedText(block.prompt);
    if (isCompletion(block, words)) return words;
  }
  return null;
}

/**
 * What a frame says when it is a mid-turn prompt's carrier: the words the CLI
 * queued, or `null` when it carries no prompt - or carries the harness's own
 * completion notice, which nobody typed.
 *
 * Exported because the conversation reads the same prompt in two carriers: the
 * frame forge echoes while the turn runs, and the `queued_command` block the
 * scan hoists the transcript's row into, which is what a page carries.
 */
export function queuedWords(message: unknown): string | null {
  const content = (message as { message?: { content?: unknown } } | null)?.message?.content;
  for (const block of blocksOf(content)) {
    if (block.type !== 'queued_command') continue;
    const words = queuedText(block.prompt);
    if (!isCompletion(block, words)) return words;
  }
  return null;
}

/** The text between two markers, and what follows the second. */
function between(text: string, open: string, close: string): [string, string] | null {
  const from = after(text, open);
  if (from === null) return null;
  const to = from.indexOf(close);
  return to === -1 ? null : [from.slice(0, to), from.slice(to + close.length)];
}

/** `'name' (org 'X')` as its two parts, from the text just after `from agent `. */
function sender(rest: string): { from: string; org: string } | null {
  if (!rest.startsWith("'")) return null;
  const name = rest.indexOf("' (org '");
  if (name === -1) return null;
  const org = rest.indexOf("')", name + 8);
  if (org === -1) return null;
  return { from: rest.slice(1, name), org: rest.slice(name + 8, org) };
}

/**
 * One peer message, with the one fact its row compares against the reader.
 *
 * `self` is the seat the page draws, and `null` when the fold runs without one
 * (the turn-opening probe): with no reader to compare against, the
 * counterparty carries no org tag.
 */
function peerCard(one: {
  id: string;
  row: PeerRow;
  peer: string;
  body: string;
  org: string | null;
  self: Self | null;
  status: CallStatus;
  ack?: string | null;
  seat?: SeatFacts | null;
  seats?: SeatRow[];
}): PeerCard {
  return {
    id: one.id,
    row: one.row,
    peer: one.peer,
    body: one.body,
    org: one.org !== null && (one.self === null || one.org !== one.self.org) ? one.org : null,
    status: one.status,
    ack: one.ack ?? null,
    seat: one.seat ?? null,
    seats: one.seats ?? [],
  };
}

/** What a send's own result says became of it, and a send with none is still out. */
function messageStatus(result: Block | undefined): CallStatus {
  if (result === undefined) return 'in_progress';
  return result.is_error === true ? 'failed' : 'completed';
}

/** The external kinds an inbound line draws as a row of its own. */
export type InboundKind = 'cron' | 'slack' | 'gotify' | 'voice';

/** One inbound delivery, as its row draws it. */
export interface InboundLeaf {
  /** The frame and block it arrived in, which is what the row is keyed by. */
  key: string;
  /**
   * The delivery's own kind, which the row reads for one thing: a cron fire's
   * title is its prompt's first line, so it renders as prose where the other
   * kinds' titles are names.
   */
  kind: InboundKind;
  /** The row's title: the schedule, the channel, the app, or the note's first line. */
  title: string;
  /** The whole of what arrived, which the row opens onto. */
  body: string;
  /** Whether the row reads at the warning tone: an elevated delivery. */
  elevated: boolean;
}

/**
 * What an envelope's prose turned into: a peer message, an inbound row, or a
 * line nobody typed.
 */
type Envelope =
  | { kind: 'peer'; card: PeerCard }
  | { kind: 'inbound'; inbound: InboundKind; title: string; body: string; elevated: boolean }
  | { kind: 'notice'; notice: Notice };

/**
 * The envelope text a user frame carries, when it is one this page knows.
 *
 * **A port of `forge_workspace::envelope::detect_inbound`, and it matches the
 * PRODUCER's strings rather than anything a renderer printed.** The producers
 * are `forge-workspace`'s `peers.rs` `to_prose`, `gotify.rs`'s `to_prose`,
 * `spawn.rs`'s Slack bundle and `voice.rs`'s note dispatch; the `[Cron]` arm
 * is an older server's live frame that no current producer emits. A matcher
 * written from a view's
 * rendered output fires on nothing, and the failure is silent - the envelope
 * draws as the reader's own turn, which is a thing that looks like content
 * rather than like a bug.
 *
 * **Three of the arms below are the shapes a transcript recorded, not shapes
 * anything emits now**: the `Question`/`Reply` headers and the `Ask … failed
 * to deliver` notice belong to a session recorded before the peer surface
 * collapsed to one verb, and reopening it replays that history through this
 * same fold. They resolve to the rows the one verb produces.
 *
 * The header is everything between `[` and the first `]`, which matters for
 * the recorded kinds that carry a trailer: a question ends `- reply with ...`
 * and a reply ends `to your earlier ask`, both inside the brackets.
 */
export function inbound(text: string, self: Self | null): Envelope | null {
  if (!text.startsWith('[')) return null;
  const close = text.indexOf(']');
  if (close === -1) return null;
  const header = text.slice(1, close);
  const tail = text.slice(close + 1);
  // The peer wrappers land their body tail `]\n\n`; the notice kinds have
  // their own spacing and are read below.
  const body = tail.startsWith('\n\n') ? tail.slice(2) : '';

  const message = header.startsWith('Message id=');
  const recordedQuestion = header.startsWith('Question id=');
  const recordedReply = header.startsWith('Reply id=');
  if (message || recordedQuestion || recordedReply) {
    const spec = header.slice(header.indexOf('=') + 1);
    const at = spec.indexOf(' from agent ');
    if (at === -1) return null;
    const who = sender(spec.slice(at + ' from agent '.length));
    if (who === null) return null;
    return {
      kind: 'peer',
      card: peerCard({
        id: spec.slice(0, at),
        row: 'arrived',
        peer: who.from,
        body,
        org: who.org,
        self,
        status: 'completed',
      }),
    };
  }

  // The target of a failure, from either the current header or a recorded one.
  const failed = header.startsWith('Message to agent ')
    ? header.slice('Message to agent '.length)
    : header.startsWith('Ask id=')
      ? after(header.slice('Ask id='.length), ' to agent ')
      : null;
  if (failed !== null && header.includes('failed to deliver:')) {
    const who = sender(failed);
    if (who === null) return null;
    const reason = (after(failed, 'failed to deliver:') ?? '').trim();
    return {
      kind: 'peer',
      card: peerCard({
        // No id of its own. Two failures from one seat in a turn are ordinary -
        // a bucket of parked messages is acked one notice per message, and a
        // resumed transcript replays them - so the fold keys this card by the
        // frame and block it arrived in rather than by a name two cards share.
        id: '',
        row: 'failed',
        peer: who.from,
        body: reason,
        org: who.org,
        self,
        status: 'failed',
      }),
    };
  }

  // `Thread` is what the server emits now. `Worker` is the same notice as it
  // reads in transcripts stored before the seat rename: reading old stored
  // data, not a compatibility shim (rule 25), so both prefixes open the row.
  const spawnFail = header.startsWith("Thread '")
    ? "Thread '"
    : header.startsWith("Worker '")
      ? "Worker '"
      : null;
  if (spawnFail !== null) {
    const opened = after(header.slice(spawnFail.length), '');
    const label = opened === null ? null : between(opened, '', "' spawn failed id=");
    if (label === null) return null;
    const reason = after(label[1], ': ') ?? '';
    return {
      kind: 'notice',
      notice: {
        severity: 'warning',

        text: `'${label[0]}' failed to spawn: ${reason}`.trimEnd(),
      },
    };
  }

  if (header.startsWith("Gotify - app '")) {
    const parts = between(header.slice("Gotify - app '".length), '', "', priority ");
    if (parts === null) return null;
    const priority = Number(parts[1]);
    if (!Number.isInteger(priority)) return null;
    // A Gotify body sits one newline tail `]`: a title line, then the text.
    const raw = tail.startsWith('\n') ? tail.slice(1) : tail;
    const cut = raw.indexOf('\n');
    const title = cut === -1 ? raw : raw.slice(0, cut);
    const message = cut === -1 ? '' : raw.slice(cut + 1);
    return {
      kind: 'inbound',
      inbound: 'gotify',
      title: `${parts[0]} \u{b7} priority ${priority}`,
      body: `${title}\n${message}`.trimEnd(),
      elevated: priority >= 5,
    };
  }

  if (header.startsWith("Slack - workspace '")) {
    const parts = between(header.slice("Slack - workspace '".length), '', "', ");
    if (parts === null) return null;
    const cut = tail.indexOf('\n');
    if (cut === -1) return null;
    const rest = tail.slice(cut + 1);
    const split = rest.indexOf(': ');
    if (split === -1) return null;
    const author = rest.slice(0, split);
    const said = rest.slice(split + 2);
    // A bundle's members each name their own author, so the header names none
    // of them - and an id or the producer's `unknown` is not a name.
    const tailHead = tail.slice(0, cut);
    const bundle = /\(\d+ messages\)/.test(tailHead);
    const named = bundle || author === 'unknown' || isSlackId(author) ? null : author;
    // A late block carries its age in the tail; the title says so, or a
    // week-old message reads as a fresh ask until the row is opened.
    const age = /, (\d+)([dh]) old/.exec(tailHead);
    const stale = age === null ? '' : ` \u{b7} ${age[1] ?? ''}${age[2] ?? ''} old`;
    const head =
      (named === null
        ? `${parts[0]} \u{b7} ${parts[1]}`
        : `${parts[0]} \u{b7} ${parts[1]} \u{b7} ${named}`) + stale;
    return {
      kind: 'inbound',
      inbound: 'slack',
      title: head,
      body: said.trimEnd(),
      elevated: false,
    };
  }

  // An older server's live frame: the `[Cron]` wrapper this client used to
  // receive before the block moved onto the row itself. No transcript ever
  // recorded it - the file holds the raw prompt - so only a live frame from
  // a server older than v39 takes this arm.
  if (header === 'Cron') {
    return { kind: 'inbound', inbound: 'cron', title: firstLine(body), body, elevated: false };
  }

  if (header === 'Voice') {
    return { kind: 'inbound', inbound: 'voice', title: firstLine(body), body, elevated: false };
  }

  return null;
}

/**
 * The schedule block a user frame carries, when a fired prompt drew it.
 *
 * **The row's own data, on both paths.** The live frame and the row a reload
 * replays carry the same `cron` field, filled from the pairing the dispatch
 * recorded, so the client draws the block from the row and keeps no pairing
 * of its own. A frame no schedule produced carries no field.
 */
function cronBlockOf(frame: Frame): { cron_id: string; description: string | null } | null {
  const held = obj(frame['cron']);
  const id = held['cron_id'];
  if (typeof id !== 'string' || id === '') return null;
  const description = held['description'];
  return {
    cron_id: id,
    description: typeof description === 'string' && description.trim() !== '' ? description : null,
  };
}

/** How one message-sending tool's input names its target and its body. */
interface MessageTool {
  /** The input key carrying the message. */
  body: string;
  /** Where the target sits: a slot's address, or a bare name. */
  target: 'address' | 'name' | 'label';
}

/**
 * Every tool a message card draws for.
 *
 * `agents__send_message` is the live one; the six below it are what a
 * transcript recorded before the verbs were folded holds, and reopening one
 * draws those rows again. Each recorded name kept its own input shape, so the
 * table carries the shape rather than assuming the live one.
 */
const MESSAGE_TOOLS: Readonly<Record<string, MessageTool>> = {
  mcp__forge__agents__send_message: { body: 'message', target: 'address' },
  // replay-only: agents__ask
  mcp__forge__agents__ask: { body: 'prompt', target: 'address' },
  // replay-only: agents__tell
  mcp__forge__agents__tell: { body: 'message', target: 'address' },
  // replay-only: peers__ask_agent
  mcp__forge__peers__ask_agent: { body: 'prompt', target: 'name' },
  // replay-only: peers__tell_agent
  mcp__forge__peers__tell_agent: { body: 'message', target: 'name' },
  // replay-only: workers__ask
  mcp__forge__workers__ask: { body: 'question', target: 'label' },
  // replay-only: workers__tell
  mcp__forge__workers__tell: { body: 'message', target: 'label' },
};

/** The JSON a tool result carries, when its text is JSON at all. */
function resultJson(result: Block | undefined): unknown {
  if (result === undefined) return null;
  for (const part of bodyOf(result.content)) {
    if (part.kind !== 'text') continue;
    // The body keeps the command's escapes for the terminal box to draw; JSON
    // is read off the plain text, where a stray sequence would fail the parse
    // and read as "not JSON".
    try {
      return JSON.parse(stripEscapes(part.text)) as unknown;
    } catch {
      return null;
    }
  }
  return null;
}

/**
 * What a result said in prose, which is where a refusal puts its reason.
 *
 * A tool that answers with JSON has nothing here to read; one that refuses
 * answers with the CLI's own sentence - raw, or inside the CLI's envelope for
 * the MCP-result shape, which the fold reads off only where the call failed -
 * and that sentence is what a failure row has to show rather than the input it
 * was called with.
 */
function resultText(result: Block | undefined, failed: boolean): string | null {
  if (result === undefined) return null;
  for (const part of bodyOf(result.content, failed)) {
    // A row's tail is one plain line, so the escapes the body keeps for the
    // terminal box come off here.
    const text =
      part.kind === 'error'
        ? part.message
        : part.kind === 'text'
          ? stripEscapes(part.text).trim()
          : '';
    if (text !== '') return text;
  }
  return null;
}

/** The id and seat a send's own answer carries, as the row's ack line reads them. */
function sendAck(result: Block | undefined): string | null {
  const answer = obj(resultJson(result));
  const id = str(answer, 'id');
  const to = obj(answer['to']);
  const org = str(to, 'org');
  const project = str(to, 'project');
  const label = str(to, 'label');
  if (id === null || org === null || project === null || label === null) return null;
  return `id ${id} \u{b7} to ${org}/${project}/${label}`;
}

/** Where this session sits, from what `whoami` answered. */
function seatFacts(result: Block | undefined): SeatFacts | null {
  const answer = obj(resultJson(result));
  const slot = obj(answer['slot']);
  const org = str(slot, 'org');
  const project = str(slot, 'project');
  const label = str(slot, 'label');
  if (org === null || project === null || label === null) return null;
  return {
    org,
    project,
    label,
    path: str(answer, 'path') ?? '',
    status: str(answer, 'status') ?? '',
  };
}

/**
 * The seats a `list` answer carries, in the order the server returned them.
 *
 * **Two row shapes arrive in one array** - a project's own agent and a
 * thread, each with its own snapshot fields - and nothing in the answer
 * labels which is which, so the slot's own label does: `orchestrator` is the
 * project's agent, and anything else is a thread and carries the charter it
 * was spawned with. A row whose slot will not read is dropped rather than
 * drawn as a nameless row.
 *
 * **What a row says it is for is the reader's own address, read three
 * ways.** Only the seat the page is DRAWING names itself - the whole slot, so
 * a thread reading its own project's list does not call its siblings `this
 * session`. A project's own agent is the reader's if it is the seat being
 * read, the reader's own project's if only the project matches, and another
 * project's otherwise; every other row is a thread and carries the phrase of
 * its charter.
 *
 * **What a row is for and its liveness both depend on the shape.** A
 * project's agent has no activity to report, so its liveness is empty; a
 * thread's comes from `activity`, which is the axis that keeps moving, not
 * from the spawn outcome `status` freezes at `Running`.
 */
function seatRows(result: Block | undefined, self: Self | null): SeatRow[] {
  const answer = resultJson(result);
  if (!Array.isArray(answer)) return [];
  const rows: SeatRow[] = [];
  for (const entry of answer) {
    const one = obj(entry);
    const slot = obj(one['slot']);
    const label = str(slot, 'label');
    const project = str(slot, 'project');
    if (label === null || project === null) continue;
    const org = str(slot, 'org') ?? '';
    // The reader's own address, read twice: the whole slot is the seat the
    // page is drawing, and the org and project alone are the one it sits in.
    const inMyProject = self !== null && org === self.org && project === self.project;
    const mySeat = inMyProject && self !== null && self.label === label;
    const agent = label === 'orchestrator';
    rows.push({
      org,
      label,
      project,
      what: mySeat
        ? 'this session'
        : agent
          ? inMyProject
            ? "the project's own agent"
            : 'another project'
          : phrase(str(one, 'charter') ?? ''),
      liveness: agent ? '' : lower(str(one, 'activity') ?? str(one, 'status') ?? ''),
    });
  }
  return rows;
}

/**
 * A phrase-sized cut of `text`, for the one clause a seat row says it is for.
 *
 * The budget is the collapsed-row one the view this client replaced used: a
 * charter's first line is a sentence, and a row that shows the whole of it
 * stops reading as a row.
 */
function phrase(text: string): string {
  const line = firstLine(text);
  return line.length > 60 ? `${line.slice(0, 60).trimEnd()}\u{2026}` : line;
}

/**
 * The wire's own word for a state, as a row prints it.
 *
 * `SessionLifecycleState` and `ThreadLiveness` serialize their variants as
 * they are spelled in Rust - `Running`, `Idle` - where `PeerLiveness` is
 * snake_case, so one row's liveness read `Running` beside another's `running`.
 */
function lower(word: string): string {
  return word.charAt(0).toLowerCase() + word.slice(1);
}

/**
 * The peer card an outbound call draws, when it is one.
 *
 * **The card IS the row**: a call that draws one is not drawn as a tool row as
 * well, which is what keeps the rows one per event rather than two.
 *
 * Each name carries its own input and answer shape. A send names a target and
 * answers with the id it went out under; `whoami` answers with this seat's
 * facts and `list` with the seats it can reach, and neither names a target at
 * all. A message call with no readable target is not a card - every send names
 * one - so it draws as the tool row it would have been.
 */
function outbound(
  name: string,
  input: unknown,
  self: Self | null,
  result: Block | undefined,
  id: string,
): PeerCard | null {
  const fields = obj(input);
  const status = messageStatus(result);

  const send = MESSAGE_TOOLS[name];
  if (send !== undefined) {
    const peer =
      send.target === 'address'
        ? address(fields)
        : send.target === 'name'
          ? str(fields, 'target')
          : str(fields, 'label');
    if (peer === null) return null;
    const failed = status === 'failed';
    return peerCard({
      id,
      // A send whose own result came back in error never reached anybody, so
      // its row is the failure row rather than a second row beside it.
      row: failed ? 'failed' : 'sent',
      peer,
      // **A failure says what went wrong, not what was sent.** The row's own
      // words read `failed to deliver: <reason>`, and the reason is the
      // refusal the call came back with. A refusal with no words leaves the
      // tail off rather than putting the message under it, which would say the
      // words arrived.
      body: failed ? (resultText(result, failed) ?? '') : (str(fields, send.body) ?? ''),
      org: null,
      self,
      status,
      ack: sendAck(result),
    });
  }

  if (name === 'mcp__forge__agents__whoami') {
    return peerCard({
      id,
      row: 'whoami',
      peer: 'whoami',
      body: '',
      org: null,
      self,
      status,
      seat: seatFacts(result),
    });
  }
  if (name === 'mcp__forge__agents__list') {
    return peerCard({
      id,
      row: 'list',
      peer: 'list',
      body: '',
      org: null,
      self,
      status,
      seats: seatRows(result, self),
    });
  }
  return null;
}

/** The `${project}` or `${project}/${label}` a header shows for a call's target. */
function address(fields: Record<string, unknown>): string | null {
  const project = str(fields, 'project');
  if (project === null) return null;
  const label = str(fields, 'label');
  return label === null || label === 'orchestrator' ? project : `${project}/${label}`;
}

/**
 * The card a question call draws, with whatever the person answered.
 *
 * `settled` says the question came back with no answer on record - the turn
 * closed on it, or its own result landed without one - where the card is the
 * question's last trace rather than a record of the answer.
 */
function questionCard(input: unknown, answer: unknown, key: string, settled: boolean): Unit | null {
  const questions = obj(input)['questions'];
  const answers = obj(obj(answer)['answers']);
  const annotations = obj(obj(answer)['annotations']);
  const asked: AnsweredQuestion[] = [];

  for (const entry of Array.isArray(questions) ? questions : []) {
    const text = str(entry, 'question') ?? '';
    const options = obj(entry)['options'];
    const labels = (Array.isArray(options) ? options : [])
      .map((option) => str(option, 'label'))
      .filter((label): label is string => label !== null);

    const recorded = answers[text];
    const values = Array.isArray(recorded)
      ? recorded.filter((value): value is string => typeof value === 'string')
      : typeof recorded === 'string'
        ? [recorded]
        : [];
    // **A multi-select answer arrives JOINED** ("Dev client, App") while a
    // single pick arrives alone, so each value is read as its parts against
    // the labels - a joined string tested whole matched no label and drew
    // the reader's picks as if they had been typed.
    const parts = (value: string): string[] =>
      value
        .split(', ')
        .map((part) => part.trim())
        .filter((part) => part !== '');
    const picked = values
      .filter((value) => value !== '')
      .flatMap(parts)
      .filter((part) => labels.includes(part));
    // The annotation first: it is the field the CLI fills with what was TYPED,
    // and a selected value that is not one of the question's own labels is the
    // escape row's label - so reading values first drew "you typed: Tell the
    // agent something else" where the reader's own words should be.
    const typed =
      str(obj(annotations[text]), 'notes') ??
      values.find(
        (value) => value !== '' && parts(value).every((part) => !labels.includes(part)),
      ) ??
      null;

    asked.push({
      question: text,
      state: 'answered',
      picked_labels: picked,
      typed_note: typed === '' ? null : typed,
    });
  }
  if (asked.some((entry) => entry.picked_labels.length > 0 || entry.typed_note !== null)) {
    return { kind: 'question', key, asked };
  }
  // **A settled question with nothing recorded was never answered**, and the
  // dock that held it has cleared: the card is its only trace, so every
  // question wears the mark. A call that asked nothing has no card to build.
  if (settled && asked.length > 0) {
    return {
      kind: 'question',
      key,
      asked: asked.map((entry) => ({ ...entry, state: 'unanswered' as const })),
    };
  }
  // Anything else is a question still waiting, and the dock is its row: a card
  // here would draw the prompt twice and precede the answer that has not
  // landed. It appears the moment the answer's own frame arrives.
  return null;
}

/** One settled turn's report, from the frame that recorded it. */
function reportOf(
  frame: Frame,
  model: string | null,
  thinking: number | null,
  endedAt: string | null,
): TurnInfo {
  const usage = obj(frame.usage);
  const count = (key: string): number | null => {
    const value = usage[key];
    return typeof value === 'number' ? value : null;
  };
  return {
    running: false,
    failed: frame.is_error === true,
    duration_ms: typeof frame.duration_ms === 'number' ? frame.duration_ms : null,
    api_ms: typeof frame.duration_api_ms === 'number' ? frame.duration_api_ms : null,
    ended_at_utc: endedAt,
    model,
    thinking_tokens: thinking,
    input_tokens: count('input_tokens'),
    output_tokens: count('output_tokens'),
    cache_read_tokens: count('cache_read_input_tokens'),
    cache_written_tokens: count('cache_creation_input_tokens'),
    session_cost_usd: typeof frame.total_cost_usd === 'number' ? frame.total_cost_usd : null,
  };
}

/**
 * A word a frame carries beside the sentence that already means it.
 *
 * The frames below write their own ending into some of their sentences and
 * not others - the CLI's end reason is inside some subtypes and not others -
 * so the word is drawn exactly when the sentence does not already say it.
 */
function beside(sentence: string, word: string | null): string {
  if (word === null || word === '' || sentence.includes(word)) return sentence;
  return sentence === '' ? word : `${sentence} \u{b7} ${word}`;
}

/**
 * What a turn that failed says, from the frame that recorded the failure.
 *
 * The subtype and the reason the CLI ended the stream with are what the reader
 * is owed - `error_during_execution`, `aborted_streaming` - and the errors
 * array, when the frame carries one, is the CLI's own diagnostic of it. Both
 * go in one line, because a failure is one thing.
 */
/**
 * The core's own severity word, narrowed where it enters.
 *
 * The wire's `NoticeSeverity` is two levels, but a line this page authors
 * itself may carry the third the notice row draws (the rate-limit explainer
 * at warning); a word nobody classifies reads as informational, because a
 * line nobody can classify is not a failure to shout about.
 */
function noticeSeverity(value: unknown): NoticeSeverity {
  if (value === 'error') return 'error';
  if (value === 'warning') return 'warning';
  return 'info';
}

/**
 * The rank a notice key sits at, the `NoticeStage` order the view this client
 * replaced used (`Warning < Rejected < PlanLimitTurnError`): a later stage may
 * rewrite the line already drawn, a lower one may not.
 */
const NOTICE_STAGE = { warning: 0, rejected: 1 } as const;

/**
 * The words the view this client replaced used for a retry classification, so
 * the same failure is named the same way.
 */
function retryLabel(value: unknown): string {
  switch (value) {
    case 'authentication_failed':
    case 'billing_error':
    case 'rate_limit':
    case 'invalid_request':
    case 'server_error':
    case 'max_output_tokens':
      return value;
    default:
      return 'connection error';
  }
}

/** The delay as the view this client replaced wrote it: tenths of a second
 * past 1s, else ms. */
function retryDelay(ms: number): string {
  if (ms < 1000) return `${ms}ms`;
  const tenths = Math.floor((ms + 50) / 100);
  return `${Math.floor(tenths / 10)}.${tenths % 10}s`;
}

function turnFailure(frame: Frame): Notice | null {
  if (frame.is_error !== true) return null;
  const subtype = str(frame, 'subtype');
  const head = beside(subtype === 'success' ? '' : (subtype ?? ''), str(frame, 'terminal_reason'));
  const errors = (Array.isArray(frame.errors) ? frame.errors : []).filter(
    (one): one is string => typeof one === 'string' && one.trim() !== '',
  );
  // **The failure row is one line** (the maintainer, 2026-12-04): the head and each
  // error joined with a separator, and each error's interior whitespace
  // collapsed, because a diagnostic string from the frame may itself carry a
  // newline and the notice title draws one line. **Empty parts are filtered
  // before the join**: an empty head with a non-empty error drew
  // 'Turn failed. - boom' - a separator promising a head that is not there -
  // where 'Turn failed: boom' reads. The default head stands only when
  // nothing at all is left.
  // **`trim()`, not the string's length**: `part !== ''` passed a
  // whitespace-only head, and 'Turn failed:   - boom' still drew the
  // dangling separator (the maintainer, 2026-12-04).
  const parts = [head, ...errors.map((error) => error.replace(/\s+/g, ' ').trim())].filter(
    (part) => part.trim() !== '',
  );
  return {
    severity: 'error',
    text: parts.length === 0 ? 'Turn failed.' : `Turn failed: ${parts.join(' - ')}`,
  };
}

/**
 * Whether a task ending's words are a call row's own title in the run.
 *
 * The rule the live arm keeps and both read carriers share: the CLI opens a
 * task for a foreground call that outlives its threshold and ends it with this
 * summary, which IS the call's description - so drawing it is the same line
 * twice (#3088). **The words decide, not the ending's status**: a
 * failed ending repeats the call's title just as a completed one's does, and a
 * failure's REASON still draws because it says words the row does not. The id
 * names the row - two calls can share a description.
 */
function statedByCall(
  pending: readonly WorkRow[],
  call: string | null,
  summary: string | null,
): boolean {
  return (
    call !== null &&
    summary !== null &&
    pending.some(
      (item) => item.tag === 'call' && item.leaf.id === call && item.leaf.title === summary,
    )
  );
}

/**
 * The line a BACKGROUNDED task leaves behind, from the frame that ended it.
 *
 * The task frames arrive for every task the CLI runs, a foreground call and a
 * dispatched agent among them, and for those the note would repeat what the
 * row already says - the result that came back, or the report that is the
 * call's own body. It is drawn where the wire says the task outlives its turn.
 *
 * The harness writes its own sentence for a command that finished and only the
 * task's description for one that was stopped, so the wire's status word is
 * drawn beside the summary exactly when the summary does not already say it.
 * The tone follows `taskLevel`: red for a failure or a kill and amber for a
 * stop, the readings the ending row's glyph shares. **A clean completion is
 * green on this tail only** - the ending reads the same word through
 * `endingSeverity`, which draws the info circle - and an unknown word takes no
 * tone here and the info circle there, because it is not a failure.
 */
export function taskLine(summary: string | null, wire: string | null): TaskFact['note'] {
  // **Trimmed inside itself, so the live ending and the read carrier's own
  // fields read the same words.** The live path draws this note into the
  // task row while the notice title and the transcript's facts each trim, and
  // an untrimmed summary here drew edge newlines inside a pre-wrap body (the
  // maintainer, 2026-12-04).
  const held = summary === null ? null : summary.trim();
  if (held === null || held === '') return null;
  // **A report-shaped summary folds elsewhere.** The live frame's summary and
  // the transcript's `<result>` are the report, which the ending's own row
  // carries behind a fold (#3206); this tail is one line, so its leading
  // words are what it holds - on both paths, rather than the wall live and
  // the generated label after a reload. The cut is `previewText`'s: a mark or
  // a code point is never left half-drawn.
  const words = withoutMarks(held.includes('\n') ? joinedLine(held) : held);
  const bounded = previewText(words, NOTE_MAX);
  // **A note with no words stays empty**, so the status word does not draw a
  // separator with nothing before it.
  const said =
    wire !== null && bounded !== '' && !bounded.includes(wire)
      ? `${bounded} \u{b7} ${wire}`
      : bounded;
  const level = taskLevel(wire);
  const tone =
    level === 'error' ? 'fail' : level === 'warning' ? 'warn' : level === 'ok' ? 'sum' : null;
  return { text: said, tone };
}

/** How much of a task ending the call row's tail carries: one line. */
const NOTE_MAX = 160;

/** What the hook a frame reports has printed, as the frame spells it. */
function hookOutput(frame: Frame): string | null {
  // The two raw streams are read only where the combined output is empty: a
  // hook that wrote to one of them and not the other would otherwise draw as a
  // hook that said nothing.
  for (const key of ['output', 'stdout', 'stderr']) {
    const held = str(frame, key);
    if (held !== null && held !== '') return held;
  }
  return null;
}

/**
 * Whether the hook failed: the outcome the live frame reports, or the code it
 * exited on.
 *
 * **A cancelled or timed-out run reports no exit code** - it never finished -
 * so a rule that read only the code drew it as a clean success. The outcome is
 * the carrier the live path sends for both, and the transcript read maps its
 * persisted records onto the same words.
 */
function hookFailed(frame: Frame): boolean {
  const outcome = frame.outcome;
  if (outcome === 'error' || outcome === 'cancelled') return true;
  const exit = frame.exit_code;
  return typeof exit === 'number' && exit !== 0;
}

/**
 * The run a hook's own lifecycle frame reports, as the row's parts.
 *
 * **That a response repeats its progress rather than extending it is inferred,
 * not measured.** The progress frames' output is cumulative across every
 * captured run and the field is documented as the combined output the session
 * saw, but the capture redactor stubs every hook body value-blind, so no
 * fixture can show the response half. The body is therefore drawn whole from
 * whichever frame the run sent last.
 *
 * The event rides beside the name only where the name does not already carry
 * it, the rule the frames' own sentences are read by (`beside`).
 */
function hookRun(frame: Frame): HookRun {
  const name = str(frame, 'hook_name') ?? '';
  const fired = str(frame, 'hook_event') ?? '';
  return {
    name,
    event: fired !== '' && !name.includes(fired) ? fired : null,
    failed: hookFailed(frame),
    settled: frame.subtype === 'hook_response',
    body: hookOutput(frame),
  };
}

/**
 * What a transcript's own completion notice carries, and the fields the live
 * `task_notification` frame shares.
 *
 * A transcript holds no task frames at all - the CLI persists a background
 * task's ending as a `<task-notification>` text block - so a page read has
 * only this to end a call with, and without it the call reverts to drawing as
 * finished at launch on every reconnect.
 *
 * **The transcript adds `<result>`, the sub-agent's final text**, beside a
 * generated `<summary>` label ("Agent X finished"). Only a sub-agent ending
 * puts the same text in the live frame's own summary; a foreground Task's
 * summary is the call's description, and a background command's notice has
 * no result at all.
 */
function noticeFields(words: string): {
  call: string | null;
  status: string | null;
  summary: string | null;
  result: string | null;
} {
  const inside = (tag: string, last = false): string | null => {
    const open = words.indexOf(`<${tag}>`);
    if (open === -1) return null;
    // **A result may quote its own closing tag.** A report that mentions the
    // envelope carries `</result>` as text, so the field closes on the LAST
    // closing tag - the envelope's own.
    const close = last ? words.lastIndexOf(`</${tag}>`) : words.indexOf(`</${tag}>`, open);
    return close <= open ? null : words.slice(open + tag.length + 2, close).trim();
  };
  return {
    call: inside('tool-use-id'),
    status: inside('status'),
    summary: inside('summary'),
    result: inside('result', true),
  };
}

/**
 * The level a task's status word names, read by both places that show it: the
 * ending row's glyph and the call row's tail.
 *
 * Red is a failure or a kill and amber a stop, on both. **A clean completion
 * is green on the call row's tail only**: the ending's glyph is the notice
 * severity (`endingSeverity`), which reads a clean completion as information -
 * the info circle. A word this page does not know likewise takes no tone on
 * the tail and the info circle on the ending, because an unknown word is not a
 * failure and is not a success.
 */
function taskLevel(wire: string | null): 'ok' | 'warning' | 'error' | null {
  if (wire === 'failed' || wire === 'killed' || wire === 'error') return 'error';
  if (wire === 'stopped') return 'warning';
  if (wire === 'completed') return 'ok';
  return null;
}

/** The notice level of a task ending, off the same rule as its tail. */
function endingSeverity(status: string | null): NoticeSeverity {
  return taskLevel(status) === 'error'
    ? 'error'
    : taskLevel(status) === 'warning'
      ? 'warning'
      : 'info';
}

/**
 * A task ending as the row it draws.
 *
 * **A sub-agent's ending is its report.** For a sub-agent ending the live
 * `task_notification`'s `summary` and the transcript's `<result>` are the same
 * text - the 2.1.280 captures record a Task's ending carrying its final
 * answer verbatim - and either can run to pages of headings, tables and
 * fences. A foreground Task's summary is the call's description and a
 * background command's notice carries no result, so only a sub-agent ending
 * carries a report.
 *
 * **The row names the agent, not the report.** A folded ending's line is
 * which agent finished, drawn from the transcript's generated label when the
 * page came off disk, from the sub-agent card the agents strip reads when it
 * did not, and as a bare "Agent finished" when neither knows; the status word
 * is the row's chip, and the report is the body behind the fold. A report
 * drawn as a line was a wall of raw marks mid-conversation (#3206), and a
 * preview built out of it hid the one fact the row exists to state.
 *
 * **A body, not a line.** An ending folds when it carries a line break or
 * runs past the few hundred characters a one-line carrier can hold; anything
 * that does neither stays the plain notice it always was.
 *
 * **Only a sub-agent's ending draws an agent's line.** The fold keys the
 * shape on the text, not the task's kind, so a background command's summary
 * - which can run as long as a report - fell into the agent row and claimed
 * "Agent finished" for a command. The caller passes whether the ending is
 * provably a sub-agent's: the transcript's generated label, or a dispatch the
 * page holds. Anything else keeps its own words as a bounded preview, with
 * the whole text behind the fold.
 *
 * **The fold knows two of the three proofs the drawn row has.** The card
 * comes before the fold's own text in `Notice.svelte`'s `line` fallback
 * (label, then card, then `notice.text`), so a live ending the card names
 * needs nothing here; the label and a held dispatch are what prove the shape
 * when no card is there to name it.
 */
const ENDING_LINE_MAX = 400;

function endingNotice(
  text: string,
  status: string | null,
  label: string | null,
  agent: string | null,
  subagent: boolean,
): Notice {
  const severity = endingSeverity(status);
  if (!text.includes('\n') && text.length <= ENDING_LINE_MAX) return { severity, text };
  const line =
    label !== null && label !== ''
      ? label
      : subagent
        ? 'Agent finished'
        : previewText(withoutMarks(joinedLine(text)), ENDING_LINE_MAX);
  return { severity, text: line, label, status, agent, body: text };
}

/**
 * Fold a turn's messages into the units a view draws.
 *
 * A `turn` is one page's worth of conversation as the server cut it, so this
 * never has to decide where a turn begins: it decides how the blocks inside
 * one read.
 *
 * `live` is the caller's own fact - the turn is still being written - and it
 * cannot be read off the frames: a page read from the transcript carries no
 * result frame either, because the transcript holds none, so "no result" also
 * means "read from disk". A turn still being written draws a running report
 * from what its frames already carry.
 *
 * `ended` is the caller's OTHER half of that fact, and the default says
 * "unknown": a turn the core reports as settled is a history the CLI has
 * finished writing, so a call the frames never answered is the restart's
 * unterminated call and settles failed. The resume in the view this client
 * replaced did the same, where leaving it pending spins the row forever.
 *
 * `page` is the PAGE's own facts, not this turn's: a prompt opens a turn, so
 * a job started in one prompt and stopped in the next has its launch in a
 * turn this fold does not hold, and a sub-agent's ending arrives in a later
 * turn than its dispatch. The caller resolves them across every held turn
 * (`pageFactsOf`); the default is a page that carries none.
 */
export function fold(
  messages: readonly unknown[],
  self: Self | null = null,
  live = false,
  ended = false,
  page: PageFacts = NO_FACTS,
): Unit[] {
  const frames = messages as Frame[];
  /**
   * Every result the turn holds, by the call it answers, in arrival order.
   *
   * **A queue, not one value.** A tool_use id is not unique in a transcript:
   * the engine behind the CLI reuses `call_...` ids across separate calls -
   * measured on the backend seat, where one id carried four Read calls
   * with four different results - and a map keeping only the last one would
   * answer every earlier row with the newest result.
   *
   * **A result names the OCCURRENCE of the call it answers**, not only the
   * id: it pairs with the most recent `tool_use` carrying that id before it,
   * which is the one whose call it belongs to. That also leaves a call with
   * no result of its own (a refused call records the refusal, not a result)
   * from taking the next call's.
   */
  const results = new Map<
    string,
    { result: ReturnType<typeof blocksOf>[number]; record: unknown }
  >();
  /**
   * The occurrence of the most recent call each id named, by that id.
   *
   * **Last-wins within one frame.** Two same-id `tool_use` blocks in a single
   * assistant message would leave only the second as the pairing point; the
   * CLI emits one block per call frame, so that shape is unreachable.
   */
  const callAt = new Map<string, string>();
  /**
   * The LAST frame the turn failed on, which is what bounds the sweep.
   *
   * A call is abandoned when any failing frame follows it, so the bound is the
   * last one rather than the first: a fold holding two failing turns settles
   * both, and first-wins leaves the second turn's calls pending - the run's
   * roll-up saying work is still going, which is the complaint the interrupt
   * issue is filed about.
   *
   * **And the sweep is bounded by that frame, not by the turn.** The live path
   * accumulates every frame since the last page into ONE turn, so a sweep that
   * took the whole turn would mark calls the CLI started AFTERWARDS as failed
   * while they are still running: interrupt a turn, prompt again, and the new
   * turn's first call draws red until its own result lands.
   */
  let failedAt: number | null = null;
  /**
   * The LAST `result` frame's index, which is where the turn ENDED.
   *
   * A call opened before it that never came back is an unterminated call -
   * the restart case: forge kills and respawns the CLI mid-turn, the replayed
   * history keeps the call's `tool_use` with no result, and the resumed turn
   * never answers it. The view this client replaced settled exactly these as
   * failed on its resume ("resumed a tool call whose result never arrived"),
   * where a fold reading only failing frames leaves the row spinning forever.
   */
  let resultAt: number | null = null;
  /** What the wire reported about each backgrounded call, by call. */
  const tasks = new Map<string, TaskFact>();
  /**
   * The permission refusal frames, by the call each names.
   *
   * **A refusal is not a result**, so no frame will ever settle the call:
   * the mark has to be taken here, in the pass that runs before the row is
   * built, or the refused row spins forever. Read as the frame rather than
   * as a flag because the arm that draws the call carries it on that row
   * (#2764): the refusal is folded onto the row it names, never dropped.
   */
  const refusals = new Map<string, Denial>();
  /** The call a task belongs to, which the frames that carry one name. */
  const owners = new Map<string, string>();
  /**
   * The `Skill` calls this turn holds, by the name each asked for and with the
   * row each drew, so a body arriving behind its call still finds the row that
   * should open onto it - and does so even across a flush, because the leaf is
   * the row the list holds rather than a copy.
   */
  const skillCalls: Array<{ want: string; leaf: ToolLeaf }> = [];
  /**
   * The provider continuation block waiting for the call it continues.
   *
   * The block arrives as its own assistant message right before the call, so
   * the fold holds it until that call's row is built and anchors it there.
   * Where no drawn call follows - a `TaskStop`-skipped call, a question card
   * or its dock, a turn with no call at all - it draws the marker row instead
   * (rule 25). A live turn keeps holding it for its call, and a later block
   * supersedes an earlier one before any call arrives.
   */
  let providerState: { text: string; raw: string; key: string } | null = null;
  for (const [at, frame] of frames.entries()) {
    // A dispatched agent's frames are not the conversation, and its verdict is
    // not the session's: a sub-agent's failed result says nothing about the
    // turn the parent is still running. The drawing loop skips these frames
    // the same way, so a pre-pass that read one would finalize calls the loop
    // never drew a row for.
    if (isDispatched(frame)) continue;
    // A fatal error is the CLI's last-gasp signal before teardown: no result
    // frame follows it, so it is the turn's own verdict just as a failed
    // result is.
    if (frame.type === 'error' || (frame.type === 'result' && frame.is_error === true)) {
      failedAt = at;
    }
    if (frame.type === 'result') {
      resultAt = at;
    }
    if (frame.type === 'system') {
      const task = str(frame, 'task_id');
      const call = str(frame, 'tool_use_id');
      if (frame.subtype === 'permission_denied' && call !== null) {
        // The CLI's `message` is the line written for a reader and
        // `decision_reason` the fallback, read the way the api error's own
        // pair is: by the first that is not blank, since an empty `message`
        // would otherwise swallow a reason that is there.
        const reason =
          [str(frame, 'message'), str(frame, 'decision_reason')].find(
            (line): line is string => line !== null && line.trim() !== '',
          ) ?? null;
        refusals.set(call, { mark: 'permission_denied', reason });
      }
      if (frame.subtype === 'task_started' && call !== null) {
        if (task !== null) owners.set(task, call);
        // What the wire says about the task living past its turn, which is the
        // only case the harness's summary is worth a line: a foreground call's
        // result and a dispatch's report are already on the row.
        tasks.set(call, {
          status: 'in_progress',
          note: null,
          backgrounded: frame.is_backgrounded === true,
        });
      } else if (frame.subtype === 'task_updated' || frame.subtype === 'task_notification') {
        // `task_updated` names only the task, so an update whose own
        // `task_started` was never seen cannot be placed and is dropped rather
        // than guessed at - which is the call the view this client replaced
        // made on the same frame, and for the same reason: the wrong call
        // would be worse than none.
        const owner = call ?? (task === null ? null : (owners.get(task) ?? null));
        if (owner === null) continue;
        const held: TaskFact = tasks.get(owner) ?? {
          status: 'in_progress',
          note: null,
          backgrounded: false,
        };
        const wire = str(frame, 'status') ?? str(obj(frame.patch), 'status');
        tasks.set(owner, {
          status: taskStatus(wire) ?? held.status,
          note:
            frame.subtype === 'task_notification'
              ? taskLine(str(frame, 'summary'), wire)
              : held.note,
          backgrounded: held.backgrounded,
        });
      }
      continue;
    }
    // **A call is remembered where it opened**, so the result that follows it
    // can name that occurrence. An assistant frame's calls are not rows in
    // this pass, only the pairing points a user frame's results attach to.
    if (frame.type === 'assistant') {
      for (const [blockAt, block] of blocksOf(frame.message?.content).entries()) {
        if (block.type !== 'tool_use' && block.type !== 'server_tool_use') continue;
        const id = typeof block.id === 'string' ? block.id : '';
        if (id !== '') callAt.set(id, `${at}#${blockAt}`);
      }
      continue;
    }
    if (frame.type !== 'user') continue;
    for (const block of blocksOf(frame.message?.content)) {
      // The transcript's own ending for a backgrounded call, which arrives as
      // a text block rather than as the frames the live wire sends: a page read
      // carries no task frames at all. It closes the endings persisted in THIS
      // carrier; the same ending also reaches a transcript as a plain user row
      // carrying the same XML, and what goes unread there is the ENDING - the
      // row itself draws, as the reader's own turn, raw XML and all (#1364).
      if (block.type === 'queued_command') {
        const words = queuedText(block.prompt);
        if (!isCompletion(block, words)) continue;
        // Escapes stripped here too, the drawn-row arm's own parse: one
        // summary, read the same way wherever it is read.
        const said = noticeFields(stripEscapes(words));
        if (said.call === null) continue;
        const held = tasks.get(said.call);
        tasks.set(said.call, {
          // The word the notice carries, or the status the call already had:
          // a notice whose status is unreadable says the task ended without
          // saying how, which is not a reason to walk a finished call back to
          // running. (10 of this machine's 3,141 notices carry no status.)
          status: taskStatus(said.status) ?? held?.status ?? 'in_progress',
          note: taskLine(said.summary, said.status),
          backgrounded: true,
        });
        continue;
      }
      if (block.type === 'tool_result' && typeof block.tool_use_id === 'string') {
        // **The result belongs to the call before it**, so it names that
        // occurrence: two calls under one id are two rows, and each keeps its
        // own answer. A result with no call above it in this turn has nothing
        // to answer here.
        const owner = callAt.get(block.tool_use_id);
        if (owner !== undefined) {
          // The result's own record rides beside the block: a question is
          // drawn from it rather than from the result's text - which is the
          // CLI saying it was answered - and a mutation's hunks and its marks
          // are in it too.
          results.set(owner, { result: block, record: frame.tool_use_result });
        }
      }
    }
  }

  /** What names a unit for the list: the frame it came from, and the part in it. */
  const keyOf = (at: number, frame: Frame, part: string | number): string => {
    const id = typeof frame.uuid === 'string' ? frame.uuid : `f${at}`;
    return `${id}#${part}`;
  };

  /**
   * The name of one OCCURRENCE of a row: the id it is named by, and the frame
   * and block it arrived in.
   *
   * **An id is not unique in a transcript.** An engine can reuse a `tool_use`
   * id across separate calls, so a name built from the id alone lands on two
   * rows and Svelte's keyed each throws before either draws. The frame and
   * block cannot repeat, so the pair makes the id safe to keep in the name.
   */
  const occurrenceOf = (id: string, at: number, frame: Frame, blockAt: number): string => {
    const place = keyOf(at, frame, blockAt);
    return id !== '' ? `${id}#${place}` : place;
  };

  const units: Unit[] = [];
  /**
   * The stretch's rows, before they flush: tool calls, peer cards, thoughts,
   * hook runs and deliveries, in the order they arrived.
   *
   * A peer message does not close the calls above it, and a call does not close
   * the traffic: the list is one sequence, and an item joins it where it lands.
   */
  let pending: WorkRow[] = [];
  /**
   * The unit holding the turn's `hooks` chip, once its first silent batch has
   * landed. One chip per turn, however many batches it counts: a later silent
   * batch rewrites this unit's row in place. A batch that carries anything is
   * not silent and went into `pending` as a row of its own.
   */
  let chipUnit: Extract<Unit, { kind: 'leaves' }> | null = null;
  /**
   * The endings this fold suppressed because the page holds the dispatch
   * they name.
   *
   * **A turn must never draw as a blank band**, and the page facts can change
   * under a held turn: an older page landing can bring a dispatch the turn's
   * ending was drawn without. The suppression is right - the dispatch row is
   * the finish - but a turn left with nothing at all still needs its marker,
   * so the suppressed line is kept until the fold can tell.
   */
  const suppressed: {
    key: string;
    text: string;
    label: string | null;
    status: string | null;
    agent: string | null;
  }[] = [];
  /**
   * Whether an ending is provably a sub-agent's, which is what lets it draw
   * an agent's line (see `endingNotice`). Two claims prove it: the
   * transcript's generated label, and a dispatch the page holds. A call id
   * alone does not - a background command's notice names its call too.
   */
  const namesAnAgent = (call: string | null, label: string | null): boolean =>
    (label !== null && label !== '') || (call !== null && page.dispatches.has(call));
  let model: string | null = null;
  let thinking: number | null = null;
  /**
   * The instant the turn's own last row carried.
   *
   * A settled turn's row can only read a clock from what its frames wrote:
   * the result frame carries none, and a transcript-derived turn has no result
   * frame at all - so a page that never read one would draw the row's first
   * fact as a permanent dash.
   */
  let endedAt: string | null = null;
  /** The instant the turn's first frame carried, which is where its clock starts. */
  let startedAt: string | null = null;
  /** Whether a result frame has landed, which is what ends a live turn. */
  let sawResult = false;
  /**
   * The usage the turn's frames carry, keyed by the message each belongs to.
   *
   * The CLI draws one assistant message as several frames, one per content
   * block, and every one of them repeats the whole call's usage block - so a
   * repeat overwrites rather than adds. Summing the frames instead counts a
   * two-block message twice, which is the rule the view this client replaced
   * applied.
   */
  const usageByMessage = new Map<
    string,
    { input: number; output: number; read: number; written: number }
  >();
  /**
   * The row the last boundary opened, by index, so the continuation prompt
   * that follows it lands on that row rather than drawing as the reader's.
   */
  let lastCompaction: number | null = null;
  /**
   * The row the last local command opened, by index.
   *
   * **The CLI sends a command as two frames**: one names it, a second carries
   * what it printed (and often names it again in `commandRun`). The second
   * fills the first's row, so a command is one row - and the handle is spent
   * after the attach and dropped by any other unit, so a print cannot reach
   * back to an older command.
   */
  let localCommandAt: number | null = null;
  /** The stage each notice key sits at, so a walk-back cannot soften a line. */
  const noticeStages = new Map<string, number>();
  /**
   * The refusal notices already drawn, by the call they name.
   *
   * **Keyed by the call, not by the frame.** A refusal is one fact about one
   * call, and two frames for it would otherwise draw two rows - then two
   * units sharing a key, which stops the whole turn from mounting.
   */
  const drawnDenials = new Set<string>();
  /**
   * The calls this fold draws a row of their own for, by wire id.
   *
   * A refusal folds onto that row (#2764), because the row already says the
   * call failed and a notice under it said the same thing twice. A refusal
   * naming a call this fold holds no row for - a page opened after it, or a
   * peer message drawn as a card, which is the one card a call never also
   * draws a row for - still draws its notice, since a missing frame is worse
   * than a second one.
   */
  const callRows = new Set<string>();

  /**
   * Hang a skill's body on the call that loaded it.
   *
   * The first unclaimed call takes it - the order bodies arrive in is the order
   * their calls were made - and the row is the leaf itself, so a run that
   * flushed between the two changes nothing. `name` is the body's own evidence
   * where it carries one; `null` is a body whose text names no skill, claimed
   * by position the way the synthetic mark says it should be (#1543). `exact`
   * asks for a command's own spelling: an expansion names itself, so the loose
   * match that serves headings and paths would pair `/audit-claude` with a
   * waiting `audit` call.
   */
  const attachSkillBody = (name: string | null, body: string, exact = false): boolean => {
    for (const held of skillCalls) {
      if (held.leaf.skill !== null) continue;
      if (name !== null) {
        const names = exact ? namesCommand(held.want, name) : namesSkill(held.want, name);
        if (!names) continue;
      }
      held.leaf.skill = body;
      return true;
    }
    return false;
  };

  /**
   * Rewrite the row a hook run opened, wherever it currently sits.
   *
   * A later frame of one run replaces that run's row rather than drawing
   * beside it, in place: the list never reorders, so an update never moves a
   * row the reader is looking at. A run gathered under a session start is
   * rewritten inside that row the same way.
   */
  const rewriteHook = (key: string, run: HookRun): boolean => {
    for (const [index, item] of pending.entries()) {
      if (item.tag === 'hook' && item.key === key) {
        pending[index] = { tag: 'hook', key, run };
        return true;
      }
      if (item.tag !== 'hookgroup') continue;
      const at = item.runs.findIndex((held) => held.key === key);
      if (at === -1) continue;
      item.runs[at] = { key, run };
      return true;
    }
    for (let at = units.length - 1; at >= 0; at -= 1) {
      const unit = units[at];
      if (unit?.kind !== 'leaves') continue;
      let rewritten = false;
      unit.rows = unit.rows.map((row) => {
        if (row.tag === 'hook' && row.key === key) {
          rewritten = true;
          return { tag: 'hook', key, run };
        }
        if (row.tag !== 'hookgroup') return row;
        const where = row.runs.findIndex((held) => held.key === key);
        if (where === -1) return row;
        rewritten = true;
        const runs = [...row.runs];
        runs[where] = { key, run };
        return { ...row, runs };
      });
      if (rewritten) return true;
    }
    return false;
  };

  /**
   * Draw one hook run: under the session start it belongs to, or on its own
   * row.
   *
   * **The pending tail is the whole rule.** A start fires its hooks as one
   * burst, so they arrive with nothing between them and the burst is still
   * pending; a row that is not the start's own group ends the firing, and a
   * later one opens a new row. That keeps a resumed session's second start a
   * second row rather than folding every start the page holds into one.
   */
  const drawHook = (key: string, run: HookRun): void => {
    const start = run.event === 'SessionStart' || run.name.startsWith('SessionStart');
    if (start) {
      const tail = pending[pending.length - 1];
      if (tail?.tag === 'hookgroup' && tail.event === 'SessionStart') {
        tail.runs.push({ key, run });
        return;
      }
      pending.push({ tag: 'hookgroup', key, event: 'SessionStart', runs: [{ key, run }] });
      return;
    }
    pending.push({ tag: 'hook', key, run });
  };

  /**
   * Rewrite the line this key already drew, or open it.
   *
   * A run reports every step it takes and the row is the RUN, so a later frame
   * replaces its own line - the shape the view this client replaced drew for a
   * deduped turn notice, and why a storm is one row rather than fifty. **A
   * lower stage never replaces a higher one**: the same no-downgrade guard
   * that view kept, so a window that walks back from rejected to a warning
   * holds the line it already drew.
   */
  const upsertNotice = (key: string, stage: number, notice: Notice): void => {
    const held = noticeStages.get(key);
    if (held !== undefined && stage < held) return;
    noticeStages.set(key, stage);
    for (let at = units.length - 1; at >= 0; at -= 1) {
      const unit = units[at];
      if (unit?.kind !== 'notice' || unit.key !== key) continue;
      units[at] = { kind: 'notice', key, notice };
      return;
    }
    push({ kind: 'notice', key, notice });
  };

  /**
   * Hang the harness's line about an image on the call that read it.
   *
   * The note arrives as a user frame right after the result. The first call
   * still owed a caption takes it - live calls before settled rows, each in
   * draw order - and a note no call holds draws as its own line instead.
   */
  const attachImageNote = (note: string): boolean => {
    // **In draw order within each list.** A turn can read two pictures, whose
    // notes arrive in the order the pictures were read; taking the nearest
    // owed picture instead would swap the captions on a turn whose results
    // land in one frame.
    for (const item of pending) {
      if (item?.tag === 'call' && item.leaf.image !== null && item.leaf.imageNote === null) {
        item.leaf.imageNote = note;
        return true;
      }
    }
    // **The call may already have settled.** A unit drawn between the result
    // and the harness's line flushes the call out of `pending`, so the
    // picture is in a drawn row before its caption arrives. The first picture
    // still owed one takes it; with none anywhere the note draws its own line
    // below.
    for (const unit of units) {
      if (unit.kind !== 'leaves') continue;
      for (const item of unit.rows) {
        if (item?.tag === 'call' && item.leaf.image !== null && item.leaf.imageNote === null) {
          item.leaf.imageNote = note;
          return true;
        }
      }
    }
    return false;
  };

  /** Attach a continuation prompt to the compaction row it belongs under. */
  const attachContinuation = (text: string, key: string): void => {
    flushWork();
    const row = lastCompaction;
    const held = row === null ? undefined : units[row];
    if (row !== null && held !== undefined && held.kind === 'compaction') {
      units[row] = { ...held, summary: text };
      return;
    }
    // No boundary frame reached this fold, so the prompt's own row carries
    // what it has: the cut happened, whatever the wire said about it.
    units.push({
      kind: 'compaction',
      key,
      trigger: null,
      preTokens: null,
      postTokens: null,
      summary: text,
    });
    lastCompaction = units.length - 1;
  };

  /** The running totals across the distinct messages seen so far, or null before any. */
  const liveUsage = (): { input: number; output: number; read: number; written: number } | null => {
    if (usageByMessage.size === 0) return null;
    const totals = { input: 0, output: 0, read: 0, written: 0 };
    for (const held of usageByMessage.values()) {
      totals.input += held.input;
      totals.output += held.output;
      totals.read += held.read;
      totals.written += held.written;
    }
    return totals;
  };

  /**
   * Whether a work row draws a message that arrived into the turn: a peer
   * message, or a delivery from an external app.
   */
  const arrivedRow = (row: WorkRow): boolean =>
    row.tag === 'inbound' || (row.tag === 'card' && row.card.row === 'arrived');

  /**
   * Whether a unit is nothing but messages that arrived after the last output.
   *
   * **The peer card is the shape the transcript keeps in the turn it
   * interrupted** - a bracket-led envelope the CLI presses in opens no turn -
   * so the drawn row is what says one landed, and the reader's own words ride
   * the same carrier. A
   * delivery is the same: a cron fire, a Slack message or a Gotify push
   * carries its own prompt in; one taken at a turn's end belongs to the next,
   * and one absorbed mid-turn belongs to the turn it interrupted.
   */
  const arrivedAfterOutput = (unit: Unit): boolean => {
    // **The interrupt marker is the user row that is not a message**: the CLI
    // writes it INSIDE the turn it ended (#1323), so it stays above the report
    // whatever came before it.
    if (unit.kind === 'user') return !isInterruptText(unit.text);
    if (unit.kind !== 'leaves') return false;
    return unit.rows.length > 0 && unit.rows.every(arrivedRow);
  };

  /**
   * Where the turn's report row belongs: after the work it closed, and before
   * the messages that arrived after the last of it.
   *
   * A user or peer message that lands after the assistant's final output
   * starts the next turn, so the closing line is placed ahead of it rather
   * than after it. One with assistant work after it was genuinely mid-turn and
   * keeps its place. A turn whose every row is one of these has nothing for
   * the row to close yet, so it stays at the end. A work unit ENDING in
   * messages is split, so the calls above them keep their side of the line
   * (the maintainer, #2766).
   */
  const reportPlace = (): number => {
    let at = units.length;
    while (at > 0) {
      const held = units[at - 1];
      if (held === undefined) break;
      if (arrivedAfterOutput(held)) {
        at -= 1;
        continue;
      }
      if (held.kind !== 'leaves') break;
      let cut = held.rows.length;
      while (cut > 0) {
        const row = held.rows[cut - 1];
        if (row === undefined || !arrivedRow(row)) break;
        cut -= 1;
      }
      if (cut === held.rows.length) break;
      // Two units in the one's place: the work keeps its name, and the
      // messages take a name of their own off it, stable across folds. A card
      // the reader had opened closes when a split appears (PeerRow keeps its
      // own state); accepted, and it is the only thing the split costs.
      units.splice(
        at - 1,
        1,
        { kind: 'leaves', key: held.key, rows: held.rows.slice(0, cut) },
        { kind: 'leaves', key: `${held.key}#after`, rows: held.rows.slice(cut) },
      );
      return at;
    }
    return at === 0 ? units.length : at;
  };

  const flushWork = (): void => {
    const items = pending;
    pending = [];
    // The first item is the guard and the unit's name in one: it always
    // carries its own id, so no counter is invented here - one would move as
    // the turn grows, which is the remount this keying exists to stop.
    const first = items[0];
    if (first === undefined) return;
    units.push({
      kind: 'leaves',
      key: rowKey(first),
      rows: items,
    });
  };

  const push = (unit: Unit): void => {
    flushWork();
    units.push(unit);
    // Any unit between a command's name and its print closes the handle: the
    // print belongs to the command it follows, not to an older row.
    localCommandAt = null;
  };

  /**
   * Draw a continuation block that cannot anchor to a call.
   *
   * The block anchors to the first call after it that draws a row; where none
   * does - a `TaskStop`-skipped call, a question card or its dock, a callless
   * turn - it draws the marker row where it arrived, and the payload stays
   * behind the open (rule 25).
   */
  const drawOrphanProviderState = (): void => {
    if (providerState === null) return;
    const held = providerState;
    providerState = null;
    push({
      kind: 'notice',
      key: held.key,
      notice: providerStateMarker(held.text, held.raw),
    });
  };

  /**
   * The `hooks` chip a silent batch draws, at the batch's own fold position.
   *
   * **A stop is a row of the turn's work like any other**, so it keeps the
   * place its frame has: the pending work above it flushes, the chip joins the
   * run that closes there, and every row the turn gains after the stop draws
   * below it. The chip used to be spliced at the END of the fold instead,
   * with no position at all - so a live turn, re-folded under every arriving
   * frame, kept re-deriving it as its last row and grew upward beneath it
   * (#3092).
   *
   * One chip per turn, however many stops ran: a later silent batch rewrites
   * the same row with the count grown, and the row keeps the key of the batch
   * that first drew it, so it is named the same across every fold of the
   * turn.
   */
  const drawSilent = (batch: HookBatchLeaf): void => {
    flushWork();
    // **The chip is the LAST row of its unit.** The first batch joins the run
    // that closed at the stop, so the work above it keeps its own rows and the
    // chip sits under them; matching the first row instead missed every such
    // chip and drew a second one for each later stop.
    const held = chipUnit?.rows[chipUnit.rows.length - 1];
    if (chipUnit !== null && held !== undefined && held.tag === 'hookfoot') {
      const foot: Extract<WorkRow, { tag: 'hookfoot' }> = {
        ...held,
        batches: [...held.batches, batch],
        actions: held.actions + batch.actions,
      };
      const replaced = { ...chipUnit, rows: [...chipUnit.rows.slice(0, -1), foot] };
      const at = units.indexOf(chipUnit);
      // The unit is the one this fold pushed, and nothing is inserted before
      // it: units append, and a result's splice lands after the last unit
      // that is not an arrived row. The push is a fallback that keeps the
      // batch drawn if that ever stops holding.
      if (at < 0) units.push(replaced);
      else units[at] = replaced;
      chipUnit = replaced;
      return;
    }
    const foot: Extract<WorkRow, { tag: 'hookfoot' }> = {
      tag: 'hookfoot',
      key: `${batch.key}#hookfoot`,
      batches: [batch],
      actions: batch.actions,
    };
    const prior = units[units.length - 1];
    if (prior !== undefined && prior.kind === 'leaves') {
      // The run the stop closed keeps the chip as its last row, which draws it
      // with the work's own spacing rather than as a block of its own.
      const grown = { ...prior, rows: [...prior.rows, foot] };
      units[units.length - 1] = grown;
      chipUnit = grown;
      return;
    }
    chipUnit = { kind: 'leaves', key: foot.key, rows: [foot] };
    units.push(chipUnit);
  };

  for (const [at, frame] of frames.entries()) {
    // A sub-agent's frames are the SUBAGENTS surface's, not the chat's.
    if (isDispatched(frame)) continue;
    // Whether this call was open when the turn ENDED: one before a failing
    // frame is a call the failure abandoned, one before any result frame is a
    // call the turn closed on, and - when the caller says the turn's history
    // is CLOSED - any call the frames never answered, which is the restart's
    // unterminated call: the resumed turn never brings its result, and a fold
    // reading only boundaries leaves the row spinning forever. A call opened
    // after a boundary is one the CLI is still running.
    //
    // **One stated divergence from the view this client replaced** (rule 24):
    // its normal turn-end sweep drew a still-open call COMPLETED, where this
    // settles it failed. The two can only disagree when a turn ends CLEANLY
    // with a foreground call unanswered - the interrupted shapes carry an
    // error result, where both sides already say failed - and failed is the
    // honest word for a call that never came back.
    const abandoned =
      (failedAt !== null && at < failedAt) || (resultAt !== null && at < resultAt) || ended;

    // Watched before anything else reads the frame: whatever a turn turns out
    // to be, the clock on its own rows is the only one a later row can report.
    if (typeof frame.timestamp === 'string' && frame.timestamp !== '') {
      endedAt = frame.timestamp;
      startedAt ??= frame.timestamp;
    }

    if (frame.type === 'system') {
      // The core's own line about the seat: a command's answer, or why one
      // did not run. Nothing the CLI emitted carries it, so it is marked with
      // a subtype of its own rather than folded out of anything here.
      if (frame.subtype === 'forge_notice') {
        push({
          kind: 'notice',
          key: keyOf(at, frame, 'notice'),
          notice: { severity: noticeSeverity(frame.severity), text: str(frame, 'text') ?? '' },
        });
        continue;
      }
      // The CLI's own retry report, after a call it refused. One row per run
      // - a later attempt rewrites this line rather than drawing beside it -
      // and the words come from the view this client replaced, so a 429 storm
      // reads as a line saying why rather than as a stall.
      if (frame.subtype === 'api_retry') {
        const attempt = typeof frame.attempt === 'number' ? frame.attempt : null;
        const cap = typeof frame.max_retries === 'number' ? frame.max_retries : null;
        const delay = typeof frame.retry_delay_ms === 'number' ? frame.retry_delay_ms : null;
        if (attempt !== null && cap !== null && delay !== null) {
          const status = typeof frame.error_status === 'number' ? frame.error_status : null;
          upsertNotice('api-retry', NOTICE_STAGE.warning, {
            severity: 'warning',
            text: `API retry after ${retryLabel(frame.error)}${status === null ? '' : ` HTTP ${status}`}`,
            chip: `attempt ${attempt} / ${cap}`,
            sub: `retrying in ${retryDelay(delay)}`,
          });
        }
        continue;
      }
      // The counter arrives as a subtype of its own, and the wire's running
      // value restarts at every thinking block - so a turn's estimate is the
      // sum of its deltas rather than the last absolute one. Read before the
      // other system arms, because every one of them continues.
      if (frame.subtype === 'thinking_tokens') {
        const delta = frame.estimated_tokens_delta;
        if (typeof delta === 'number') thinking = (thinking ?? 0) + delta;
        continue;
      }
      if (frame.subtype === 'stop_hook_summary') {
        const batch = hookBatchOf(frame, keyOf(at, frame, 'hookbatch'));
        // A zero-action frame draws nothing: there is no batch to speak of.
        if (batch.actions > 0) {
          // **A row of the turn's work, where it fired.** A batch that carries
          // anything - output, an error, additional context, a prevented
          // continuation - is information the reader is owed without opening
          // it, so it keeps its own disclosure row among the calls it fired
          // between. A silent batch (the same three plugin hooks on every
          // stop, #3054) draws the turn's one chip at the same point, counted
          // and listed whole behind it.
          if (carryingBatch(batch)) pending.push({ tag: 'hookbatch', ...batch });
          else drawSilent(batch);
        }
        continue;
      }
      if (frame.subtype === 'compact_boundary') {
        const metadata = obj(frame.compact_metadata);
        // The server's serialization, not the CLI's disk spelling
        // (`preTokens`): this fold has no link to the type it reads, so a
        // rename would stop matching in silence.
        const count = (key: string): number | null => {
          const held = metadata[key];
          return typeof held === 'number' ? held : null;
        };
        push({
          kind: 'compaction',
          key: keyOf(at, frame, 'compaction'),
          trigger: str(metadata, 'trigger'),
          preTokens: count('pre_tokens'),
          postTokens: count('post_tokens'),
          summary: null,
        });
        lastCompaction = units.length - 1;
        continue;
      }
      // A hook's own lifecycle: one row per run, because the frames are one
      // hook's start, its interim output and its ending - the later frames
      // rewrite the run's own row rather than drawing beside it. A session
      // start is the exception: its hooks arrive as one burst, so the firing
      // is one row with the runs inside it. Either way the row lands where it
      // fired, so a hook that fired between two calls sits among them.
      if (
        frame.subtype === 'hook_started' ||
        frame.subtype === 'hook_progress' ||
        frame.subtype === 'hook_response'
      ) {
        const run = str(frame, 'hook_id');
        // A frame with no id can be paired with no other, so it draws as itself
        // rather than being folded onto a run it may not belong to.
        const key = run === null ? keyOf(at, frame, 'hook') : `hook-${run}`;
        if (run !== null && rewriteHook(key, hookRun(frame))) continue;
        drawHook(key, hookRun(frame));
        continue;
      }
      // **The system subtypes the fold had no arm for**, each a line the
      // session was told and the reader was not. They draw provisional - the
      // subtype as the mark, the whole frame behind the open - so the shape
      // is visible and can be decided later rather than dropped (rule 25).
      if (frame.subtype === 'permission_denied') {
        const id = str(frame, 'tool_use_id');
        // The call row already carries the refusal it was settled by: its
        // chip names the frame's subtype and its body the reason. A second
        // row under it repeated the same fact (#2764).
        if (id !== null && callRows.has(id)) continue;
        const key = id === null ? keyOf(at, frame, 'permission_denied') : `denied-${id}`;
        if (!drawnDenials.has(key)) {
          drawnDenials.add(key);
          // Trimmed at construction: the title is one line, and a frame's
          // edge newline would draw an empty line box inside the row (the
          // maintainer, 2026-12-04). **The first NON-BLANK of the two**, the
          // way the call row's reason and the notice's own reason fact read:
          // `??` kept an empty-string `message` and swallowed a
          // `decision_reason` that was there.
          const tool = (str(frame, 'tool_name') ?? 'a tool').trim();
          const reason =
            [str(frame, 'message'), str(frame, 'decision_reason')]
              .find((line): line is string => line !== null && line.trim() !== '')
              ?.trim() ?? '';
          push({
            kind: 'notice',
            key,
            notice: provisional(
              'permission_denied',
              'error',
              `${tool} refused${reason === '' ? '' : `: ${reason}`}`,
              frame,
              facts(
                fact('tool', str(frame, 'tool_name')),
                fact('call', str(frame, 'tool_use_id')),
                // The same first-non-blank find the title takes (the
                // maintainer, 2026-12-04): `decision_reason ?? message` kept
                // an empty-string decision_reason over a message that says
                // the reason, which the title then drew.
                fact('reason', reason === '' ? null : reason),
                fact('decision', str(frame, 'decision_reason_type')),
              ),
            ),
          });
        }
        continue;
      }
      if (frame.subtype === 'api_error') {
        const error = obj(frame.error);
        // **`formatted` first, and the first NON-BLANK of the two.** The
        // CLI's `message` is the raw provider body serialised into a string
        // on real rows (a wall of JSON on the commonest error there is),
        // while `formatted` is the line written for a reader - and an empty
        // `formatted` must not swallow the row's words.
        const said = (
          [str(error, 'formatted'), str(error, 'message')].find(
            (line): line is string => line !== null && line.trim() !== '',
          ) ?? 'API request failed'
        ).trim();
        const status = typeof error.status === 'number' ? ` HTTP ${error.status}` : '';
        const attempt = typeof frame.retryAttempt === 'number' ? frame.retryAttempt : null;
        const cap = typeof frame.maxRetries === 'number' ? frame.maxRetries : null;
        const delay = typeof frame.retryInMs === 'number' ? frame.retryInMs : null;
        // One row per run, the way the CLI's retry line is: a storm of
        // attempts is one incident, not a column of identical lines.
        upsertNotice('api-error', NOTICE_STAGE.warning, {
          ...provisional(
            'api_error',
            str(frame, 'level') === 'error' ? 'error' : 'warning',
            `${said}${status}`,
            frame,
            facts(
              fact('message', said),
              fact('status', typeof error.status === 'number' ? `HTTP ${error.status}` : null),
              fact('level', str(frame, 'level')),
              fact('attempt', attempt === null || cap === null ? null : `${attempt} of ${cap}`),
              fact('retry in', delay === null ? null : retryDelay(delay)),
            ),
          ),
          ...(attempt === null || cap === null ? {} : { chip: `attempt ${attempt} / ${cap}` }),
          ...(delay === null ? {} : { sub: `retrying in ${retryDelay(delay)}` }),
        });
        continue;
      }
      if (frame.subtype === 'informational') {
        const level = str(frame, 'level');
        // **The title is one line, so its words are trimmed.** Frame text
        // arrives with whatever edge newlines the CLI wrote, and under the
        // notice title's `pre-line` a leading or trailing one drew an empty
        // line box above or below the words (the maintainer, 2026-12-04). A
        // frame with no words at all falls through and draws as itself below
        // rather than as a blank line.
        const content = str(frame, 'content')?.trim() ?? '';
        if (content !== '') {
          push({
            kind: 'notice',
            key: keyOf(at, frame, 'informational'),
            notice: provisional(
              'informational',
              level === 'error' ? 'error' : level === 'warning' ? 'warning' : 'info',
              content,
              frame,
              facts(fact('content', str(frame, 'content')), fact('level', level)),
            ),
          });
          continue;
        }
      }
      // **The turn ran on a different model than the seat's own.** The CLI's
      // fallback chain, a refusal retry and the Fable consent gate all end in
      // one of these; the row is the only place a reader learns that the
      // words above came from a model the header does not name. One shape for
      // the family, the subtype as the mark so the wire's own kind stays
      // visible, and the frame itself behind the open.
      if (
        frame.subtype === 'model_fallback' ||
        frame.subtype === 'model_refusal_fallback' ||
        frame.subtype === 'model_refusal_no_fallback' ||
        frame.subtype === 'model_consent_fallback'
      ) {
        push({
          kind: 'notice',
          key: keyOf(at, frame, 'model_fallback'),
          notice: provisional(
            frame.subtype,
            'warning',
            (str(frame, 'content') ?? 'The session changed model.').trim(),
            frame,
            facts(
              fact('trigger', str(frame, 'trigger')),
              fact('original model', str(frame, 'original_model')),
              fact('fallback model', str(frame, 'fallback_model')),
              fact('scope', str(frame, 'scope')),
              fact('refusal category', str(frame, 'api_refusal_category')),
              fact('persisted as default', frame['persisted_as_default'] === true ? 'true' : null),
            ),
          ),
        });
        continue;
      }
      // **The memory subsystem surfaced files into this turn.** One line per
      // recall frame, never one per memory: the frame already carries the
      // list, and a reader wants to know that the turn was given context and
      // where it came from. The paths stay in the open body rather than in
      // the line, so a recall of twenty files is still one readable row.
      if (frame.subtype === 'memory_recall') {
        const memories = Array.isArray(frame['memories']) ? frame['memories'] : [];
        const fields: NoticeField[] = [];
        for (const memory of memories) {
          const held = obj(memory);
          const path = str(held, 'path');
          const content = str(held, 'content');
          // A `<synthesis:DIR>` path is a sentinel, not a file; the body is
          // the memory a reader can use.
          if (path !== null && !path.startsWith('<synthesis:')) {
            fields.push({ label: 'path', value: path });
          }
          if (content !== null && content !== '') fields.push({ label: 'content', value: content });
        }
        const count = memories.length;
        push({
          kind: 'notice',
          key: keyOf(at, frame, 'memory_recall'),
          notice: provisional(
            'memory_recall',
            'info',
            `Recalled ${count} ${count === 1 ? 'memory' : 'memories'}`,
            frame,
            fields,
          ),
        });
        continue;
      }
      // **A local slash command names itself and prints, in one frame or
      // two.** 2.1.280 sends one frame with the `<command-name>` tag (or a
      // headless bare `/name args`), the stdout and `commandRun`; older CLIs
      // send name and print apart. The print fills the row the name opened,
      // and `named` opens a row only. The wire's name is `local_command`; the
      // schema's `local_command_output` is stale. There is no twin: forge
      // reads the raw system frames.
      if (frame.subtype === 'local_command') {
        const content = str(frame, 'content') ?? '';
        const run = obj(frame['commandRun']);
        const runCommand = str(run, 'command');
        const tag = /<command-name>([\s\S]*?)<\/command-name>/.exec(content)?.[1]?.trim();
        const bare = /^\s*(\/[^\n]*)/.exec(content)?.[1]?.trim() ?? null;
        const rawName =
          runCommand !== null && runCommand !== ''
            ? runCommand
            : tag !== undefined && tag !== ''
              ? tag
              : bare !== null && bare !== ''
                ? bare
                : null;
        // `commandRun.command` drops the leading slash; one command reads one
        // way whichever carrier named it.
        const named = rawName === null || rawName.startsWith('/') ? rawName : `/${rawName}`;
        const printed = [
          ...content.matchAll(/<local-command-(stdout|stderr)>([\s\S]*?)<\/local-command-\1>/g),
        ]
          .map((match) => match[2]?.trim() ?? '')
          .filter((line) => line !== '');
        const output = printed.length === 0 ? null : printed.join('\n');
        const open = localCommandAt === null ? null : (units[localCommandAt] ?? null);
        const last = units[units.length - 1] ?? null;
        if (
          output !== null &&
          localCommandAt !== null &&
          open !== null &&
          open === last &&
          open.kind === 'notice' &&
          open.notice.mark === 'local_command' &&
          !(open.notice.fields ?? []).some((field) => field.label === 'output')
        ) {
          // The print's own facts and frame ride with the output; the row
          // keeps the name frame's raw and gains the print's beside it.
          const held = new Set(
            (open.notice.fields ?? []).map((field) => `${field.label}\u0000${field.value}`),
          );
          const extra = facts(
            fact('args', run['args'] === undefined ? null : brief(run['args'])),
            fact('level', str(frame, 'level')),
            fact(
              'context usage',
              frame['contextUsage'] === undefined ? null : brief(frame['contextUsage']),
            ),
            fact(
              'usage report',
              frame['usageReport'] === undefined ? null : brief(frame['usageReport']),
            ),
          ).filter((field) => !held.has(`${field.label}\u0000${field.value}`));
          units[localCommandAt] = {
            kind: 'notice',
            key: open.key,
            notice: {
              ...open.notice,
              fields: [...facts(fact('output', output)), ...(open.notice.fields ?? []), ...extra],
              raw: `${open.notice.raw ?? ''}\n${JSON.stringify(frame)}`,
            },
          };
          localCommandAt = null;
          continue;
        }
        push({
          kind: 'notice',
          key: keyOf(at, frame, 'local_command'),
          notice: provisional(
            'local_command',
            noticeSeverity(str(frame, 'level')),
            `Ran ${named ?? 'a local command'}`,
            frame,
            facts(
              fact('args', run['args'] === undefined ? null : brief(run['args'])),
              fact('output', output),
              fact('level', str(frame, 'level')),
              fact(
                'context usage',
                frame['contextUsage'] === undefined ? null : brief(frame['contextUsage']),
              ),
              fact(
                'usage report',
                frame['usageReport'] === undefined ? null : brief(frame['usageReport']),
              ),
            ),
          ),
        });
        localCommandAt = units.length - 1;
        continue;
      }
      // **A sticky fact about the project, not a turn event.** The CLI names
      // a platform it saw - from the conversation or its project scan - and
      // the row is quiet because the fact is background. The bundle claims at
      // most one per kind per conversation from each source, unconfirmed by a
      // capture; the trigger says which evidence fired.
      if (frame.subtype === 'dev_intent') {
        const kind = str(frame, 'kind');
        push({
          kind: 'notice',
          key: keyOf(at, frame, 'dev_intent'),
          notice: provisional(
            'dev_intent',
            'info',
            kind === null ? 'Project development intent' : `Project: ${devIntentLabel(kind)}`,
            frame,
            facts(fact('trigger', str(frame, 'trigger'))),
          ),
        });
        continue;
      }
      if (frame.subtype === 'notification') {
        push({
          kind: 'notice',
          key: keyOf(at, frame, 'notification'),
          notice: provisional(
            'notification',
            str(frame, 'priority') === 'immediate' ? 'warning' : 'info',
            (str(frame, 'text') ?? '').trim(),
            frame,
            facts(
              fact('text', str(frame, 'text')),
              fact('priority', str(frame, 'priority')),
              fact('key', str(frame, 'key')),
            ),
          ),
        });
        continue;
      }
      // **The CLI's own report that a command moved the repository belongs to
      // the tree, not the conversation.** The strip above the composer states
      // it for a moment and the tree row re-reads on the frame; a chat row
      // would be a second place for the same fact. The frame keeps its role
      // as the re-read trigger (the server's `repo_nudge`), and the strip is
      // where a reader meets it.
      if (frame.subtype === 'vcs_state_changed') continue;
      // **A change from this session went out for review, or linked the
      // session to one.** The four transitions a reader would otherwise miss
      // - the change appearing, landing, closing and reopening - keep a row;
      // every other action is state of the change itself, and the strip's PR
      // row carries it after the core's own lookup. The row names what the
      // session did, with the URL a reader opens as its quiet tail.
      if (frame.subtype === 'code_change_published') {
        const action = str(frame, 'action');
        if (
          action !== 'created' &&
          action !== 'merged' &&
          action !== 'closed' &&
          action !== 'reopened'
        ) {
          continue;
        }
        const provider = str(frame, 'provider');
        const repo = str(frame, 'repo');
        const identifier = str(frame, 'identifier');
        const branch = str(frame, 'branch');
        const url = str(frame, 'url');
        const noun = changeNoun(provider);
        push({
          kind: 'notice',
          key: keyOf(at, frame, 'published'),
          notice: {
            ...provisional(
              'code_change_published',
              'info',
              `${noun}${identifier === null ? '' : ` #${identifier}`} ${action}${
                repo === null ? '' : ` in ${repo}`
              }`,
              frame,
              facts(
                fact('action', action),
                fact('provider', provider),
                fact('repository', repo),
                fact('change', identifier),
                fact('branch', branch),
                fact('url', url),
              ),
            ),
            ...(url === null ? {} : { sub: url }),
          },
        });
        continue;
      }
      // **A system subtype this build has no arm for draws as itself**, the
      // same default the top-level catch-all keeps, so one the CLI adds is
      // seen on the day it arrives rather than waiting for an arm. Only the
      // subtypes whose row is drawn elsewhere stay silent here.
      const system = str(frame, 'subtype');
      // **A dispatch's progress is its card's; a workflow's has no card.** A
      // `Task`/`Agent` subagent gets a card on the agents surface, carrying
      // its state, its activity, its call tail, its duration and its counts,
      // so its progress ticks draw nothing here. A `Workflow` call builds no
      // card, so its phase and agent tree has no other surface and keeps the
      // row below - a tick drawn nowhere is a tick the reader never sees.
      if (system === 'task_progress' && !Array.isArray(frame['workflow_progress'])) continue;
      // **The live carrier of a background completion.** The wire sends this
      // frame and no user row, so drawing it here is what keeps the live and
      // read paths one obligation: the read's carrier is the notice row the
      // CLI persisted, and both draw the same line. An agent's ending draws on
      // its dispatch row instead, so its notice stays off the page.
      if (system === 'task_notification') {
        const call = str(frame, 'tool_use_id');
        // **Trimmed at the fold.** The summary is the notice's one title line,
        // and an edge newline in it drew an empty line box inside the row (the
        // maintainer, 2026-12-04); trimming here also lets the call-row
        // comparison below read the same words the row carries.
        const summary = str(frame, 'summary')?.trim() ?? null;
        const status = str(frame, 'status');
        const shown = summary !== null && summary !== '';
        if (shown && call !== null && page.dispatches.has(call)) {
          // The ending's row is the dispatch row; kept only as this turn's
          // marker should the turn otherwise draw nothing (below).
          suppressed.push({
            key: keyOf(at, frame, 'notice'),
            text: summary,
            label: null,
            status,
            agent: call,
          });
          continue;
        }
        // **An ending whose call row is in the current run is that row's own
        // ending** (#3088). The CLI opens a task for a foreground call that
        // outlives a few seconds and ends it with this frame, whose summary IS
        // the call's description; the call row already draws those words and
        // the task fact has already settled it, so the notice is the same line
        // twice. **The id finds the row, not the run's tail**: two calls in one
        // assistant message put the second call's row above the first call's
        // ending, and a tail check then missed the row the ending names and
        // drew its words again. A repeated `tool_use` id is no trap either:
        // every call row the run holds is asked, so the one whose title
        // carries the words is the one that answers. A call whose row has left
        // the run - other rows landed after it and the run flushed - keeps its
        // notice, because the ending is then the news.
        //
        // **Only what the call row already states is skipped** (rule 25): the
        // ending's words equal to the row's own title. **The words decide, not
        // the status**: a failed foreground call's summary is still its
        // description, so the gate keeps that duplicate out too; a failure's
        // REASON, a background command's own summary, or any wording the row
        // lacks still draws its notice. The id is what names the call - two
        // calls can share a description.
        if (shown && statedByCall(pending, call, summary)) {
          continue;
        }
        if (shown) {
          push({
            kind: 'notice',
            key: keyOf(at, frame, 'notice'),
            // The live frame carries no generated label: the row names the
            // agent from the card the dispatch id joins, and a dispatch the
            // page holds was suppressed above - so the fold itself can name
            // an agent here only from the page's own dispatch set.
            notice: endingNotice(summary, status, null, call, namesAnAgent(call, null)),
          });
          continue;
        }
        // No summary: the frame falls through and draws as itself (rule 25).
      }
      if (system === null || !SYSTEM_DRAWN_ELSEWHERE.has(system)) {
        push({
          kind: 'notice',
          key: keyOf(at, frame, 'system'),
          notice: provisional(
            system ?? 'system',
            'info',
            `unhandled frame: system${system === null ? '' : `/${system}`}`,
            frame,
            payloadFacts(frame, PROVISIONAL_PLUMBING),
          ),
        });
      }
      continue;
    }

    // A rate-limit window's state transition, as the view this client
    // replaced drew it: one notice per incident - the window's type and its
    // reset bucket - so a later frame in the same window rewrites this line
    // rather than stacking beside it, and a new window opens one of its own.
    // Allowed and unknown statuses draw nothing, which is that view's own
    // neutral rather than a drop.
    if (frame.type === 'rate_limit_event') {
      const info = obj(frame.rate_limit_info);
      const status = str(info, 'status');
      if (status === 'allowed_warning' || status === 'rejected') {
        const rejected = status === 'rejected';
        upsertNotice(
          rateLimitNoticeKey(info),
          rejected ? NOTICE_STAGE.rejected : NOTICE_STAGE.warning,
          {
            severity: rejected ? 'error' : 'warning',
            text: formatRateLimitSummary(info),
          },
        );
      }
      continue;
    }

    if (frame.type === 'assistant' && typeof frame.message?.model === 'string') {
      model = frame.message.model;
    }
    // Every assistant message carries the counters of its own call, which is
    // what the running row counts up from. A frame with no usage block adds
    // nothing; a block that is there lands as its message's own counters,
    // zero or not, and a later frame for the same message replaces them.
    if (frame.type === 'assistant' && frame.message?.usage !== undefined) {
      const usage = obj(frame.message.usage);
      const figure = (key: string): number => (typeof usage[key] === 'number' ? usage[key] : 0);
      // A frame with no id cannot be matched to its repeats, so it keys on
      // itself; every captured frame carries one.
      usageByMessage.set(
        typeof frame.message.id === 'string'
          ? frame.message.id
          : typeof frame.uuid === 'string'
            ? frame.uuid
            : `f${at}`,
        {
          input: figure('input_tokens'),
          output: figure('output_tokens'),
          read: figure('cache_read_input_tokens'),
          written: figure('cache_creation_input_tokens'),
        },
      );
    }

    if (frame.type === 'result') {
      sawResult = true;
      // A block still waiting here never found its call, and the turn is
      // closing: it draws its one line inside this turn before the report.
      drawOrphanProviderState();
      flushWork();
      // The turn ended, so a command print after it is not the same command.
      // The report below is spliced rather than pushed, and a push is what
      // would otherwise spend this handle.
      localCommandAt = null;
      const closes = reportPlace();
      units.splice(closes, 0, {
        kind: 'report',
        info: reportOf(frame, model, thinking, endedAt),
        key: typeof frame.uuid === 'string' ? frame.uuid : `result-${at}`,
      });
      // The failure is a row of its own rather than a mark on the report: the
      // view this client replaced stated it the same way, as a line under the
      // turn it belongs to, and the report row is left saying only what the
      // turn spent.
      const failure = turnFailure(frame);
      if (failure !== null) {
        units.splice(closes + 1, 0, {
          kind: 'notice',
          key: keyOf(at, frame, 'failure'),
          notice: failure,
        });
      }
      thinking = null;
      continue;
    }

    if (frame.type === 'error') {
      // No result frame follows a fatal error, so the turn closes here too.
      drawOrphanProviderState();
      // The string is all the turn leaves: no result frame follows, so there
      // is no report row to hang it on. The view this client replaced surfaced
      // the same string on the same frame, for the same reason.
      // **The string is one line**, its whitespace runs collapsed and its
      // edges trimmed before the push: a provider body serialised into the
      // frame's `error` may carry newlines, and the notice title draws one
      // line (the maintainer, 2026-12-04).
      const said = (str(frame, 'error') ?? '').replace(/\s+/g, ' ').trim();
      if (said !== '') {
        push({
          kind: 'notice',
          key: keyOf(at, frame, 'error'),
          notice: { severity: 'error', text: said },
        });
      }
      continue;
    }

    // **A frame type this build has no row for draws as itself** rather than
    // vanishing: its own type is the mark and the payload is behind the open,
    // so a frame the CLI adds is seen on the day it arrives (rule 25).
    if (frame.type !== 'assistant' && frame.type !== 'user') {
      const kind = typeof frame.type === 'string' && frame.type !== '' ? frame.type : 'untyped';
      const subtype = str(frame, 'subtype');
      push({
        kind: 'notice',
        key: keyOf(at, frame, 'frame'),
        notice: provisional(
          kind,
          'info',
          `unhandled frame: ${subtype === null ? kind : `${kind}/${subtype}`}`,
          frame,
          payloadFacts(frame, PROVISIONAL_PLUMBING),
        ),
      });
      continue;
    }

    // What the frame attached, read before its blocks are walked: the wire
    // puts the thing AFTER the words it came with, and they are one row - so
    // the words are pushed with it rather than the attachment following them
    // as a row of its own.
    const files = frame.type === 'user' ? attachmentsOf(blocksOf(frame.message?.content)) : [];
    let tookFiles = false;

    for (const [blockAt, block] of blocksOf(frame.message?.content).entries()) {
      if (block.type === 'text' && typeof block.text === 'string') {
        if (frame.type === 'user') {
          const stripped = stripEscapes(block.text);
          // The local-command family draws nothing at all: it is the reader's
          // typing in the launch terminal, and the view this client replaced
          // filtered the same heads. A decided ignore, not a dropped frame.
          if (isLocalCommand(stripped)) continue;
          // **The handoff brief opens the successor's turn.** It is one of
          // the handoff's two procedure prompts - the judgment prompt opens
          // the session handing over - and it is the transcript's own row
          // for the handoff: the block forge used to insert above the
          // exchange is gone, so this row is where the handoff draws.
          // Guarded on the `HANDOFF - ` prefix and a forge-minted id rather
          // than the words alone, because a reader may type the same words
          // and their own prompt must draw.
          if (stripped.startsWith('HANDOFF - ') && isNudgeId(promptIdOf(frame, block))) {
            pending.push({
              tag: 'procedure',
              key: keyOf(at, frame, blockAt),
              text: stripped,
              open: true,
            });
            continue;
          }
          // **The handoff's procedure prompt opens its turn.** It is forge's
          // own text asking the session to run the handoff skill, read here
          // before every other machinery claim because it is the turn's
          // opening row rather than a nudge inside one - and the calls that
          // follow it are the work it set going.
          if (isProcedureId(promptIdOf(frame, block))) {
            pending.push({ tag: 'procedure', key: keyOf(at, frame, blockAt), text: stripped });
            continue;
          }
          // A background task's end arrives as a user frame nobody typed -
          // the CLI's `<task-notification>` envelope - and draws as its own
          // summary line, never as the raw XML and never as the reader's turn
          // (#1680). No summary parsed, no claim: it falls through and draws
          // as itself, the default rule 25 keeps.
          const taskEnd = taskNotificationOf(stripped);
          if (taskEnd !== null) {
            // A task ending is a boundary this carrier passes: a held
            // continuation belongs to the turn that closed here.
            drawOrphanProviderState();
            // **A sub-agent's ending draws on the sub-agent's row.** The
            // dispatch row already carries the finish - its card flips when
            // the agent ends - so a notice beside it is the same fact twice
            // (the maintainer, 2026-11-24). The frame is not dropped: it is what that
            // row ends on, the way a tool result is what its call's row
            // carries. A call the page does not hold keeps the notice, which
            // is then the only row the fact has (rule 25).
            const said = noticeFields(stripEscapes(stripped));
            // **The report the transcript hoisted beside its generated
            // label.** For a sub-agent ending the live frame's summary and
            // this `<result>` are the same text (#3206): the report is the
            // row's body, and the label - "Agent X finished" - names the
            // agent on the row, where the live frame has no label to draw.
            const ended = said.result !== null && said.result !== '' ? said.result : taskEnd;
            const label = said.result !== null && said.result !== '' ? said.summary : null;
            const key = keyOf(at, frame, blockAt);
            if (said.call !== null && page.dispatches.has(said.call)) {
              suppressed.push({
                key,
                text: ended,
                label,
                status: said.status,
                agent: said.call,
              });
              continue;
            }
            // **A foreground call's own words draw nothing again**, the claim
            // the live arm keeps, read from the envelope a reload carries: a
            // failed ending's summary is still the call's title, and only
            // words the row lacks draw.
            if (statedByCall(pending, said.call, said.summary)) continue;
            push({
              kind: 'notice',
              key,
              notice: endingNotice(
                ended,
                said.status,
                label,
                said.call,
                namesAnAgent(said.call, label),
              ),
            });
            continue;
          }
          // The harness nudging the model after an invisible response: the
          // page's own line, never the raw bracket (#1858). A bracket this
          // does not recognize falls through and draws as itself.
          if (noOutputNudge(stripped)) {
            push({
              kind: 'notice',
              key: keyOf(at, frame, blockAt),
              notice: {
                severity: 'info',
                text: 'no visible output - the harness asked the agent to continue',
              },
            });
            continue;
          }
          // **A cron fire carries its block on the row.** The read replays the
          // prompt from a transcript with the schedule attached, and the live
          // frame carries the same field, so both paths draw the same row -
          // the block is the only carrier of the schedule, and the client
          // keeps no pairing of its own.
          const cron = cronBlockOf(frame);
          if (cron !== null) {
            pending.push({
              tag: 'inbound',
              kind: 'cron',
              key: keyOf(at, frame, blockAt),
              title: cron.description ?? firstLine(stripped),
              body: stripped,
              elevated: false,
            });
            continue;
          }
          const envelope = inbound(stripped, self);
          if (envelope !== null) {
            if (envelope.kind === 'peer') {
              // A header with no id leaves nothing in the data to name the
              // card by, so the frame and block stand in - position, but a
              // stable one, where a counter would move as the turn grows.
              pending.push({
                tag: 'card',
                card: {
                  ...envelope.card,
                  id: envelope.card.id !== '' ? envelope.card.id : keyOf(at, frame, blockAt),
                  key: occurrenceOf(envelope.card.id, at, frame, blockAt),
                },
              });
            } else if (envelope.kind === 'inbound') {
              // A delivery by Slack, Gotify or voice joins the work as a row
              // of its own kind, the way a family's calls do - one shape for
              // every row, so a new external kind is a row and a glyph.
              pending.push({
                tag: 'inbound',
                kind: envelope.inbound,
                key: keyOf(at, frame, blockAt),
                title: envelope.title,
                body: envelope.body,
                elevated: envelope.elevated,
              });
            } else {
              push({ kind: 'notice', key: keyOf(at, frame, blockAt), notice: envelope.notice });
            }
            continue;
          }
          // The harness talking to the model is not the reader talking: the
          // reminder draws as a line of its own, so no turn claims words
          // nobody typed.
          if (isSkillReminder(stripped)) {
            push({
              kind: 'notice',
              key: keyOf(at, frame, blockAt),
              notice: { severity: 'info', text: stripped },
            });
            continue;
          }
          // Same rule for the frames nobody typed that arrive as the
          // reader's: a loaded skill's body, a slash command's expanded
          // prompt and a compaction's continuation prompt. Each rides the row
          // it belongs to rather than the reader's own.
          const skill = skillBody(stripped);
          const command = commandBodyOf(frame, stripped);
          const carrier = skill ?? command;
          const carried = carrier?.name ?? headingNameOf(stripped);
          if (carried !== null) {
            if (attachSkillBody(carried, carrier?.body ?? stripped.trim(), command !== null)) {
              continue;
            }
            // Unclaimed: a body carrying its own name still gets a row of its
            // own rather than being dropped; a heading frame is an ordinary
            // user frame and falls through as it always did.
            if (carrier !== null) {
              push({
                kind: 'skill',
                key: keyOf(at, frame, blockAt),
                name: carrier.name,
                body: carrier.body,
              });
              continue;
            }
          }
          if (isContinuation(stripped)) {
            attachContinuation(stripped, keyOf(at, frame, blockAt));
            continue;
          }
          // The harness's own line about the image the call above it just
          // read: it is the picture's caption on that call's row, not a turn
          // of the reader's own.
          const note = imageNoteOf(stripped);
          if (note !== null) {
            if (!attachImageNote(note)) {
              push({
                kind: 'notice',
                key: keyOf(at, frame, blockAt),
                notice: { severity: 'info', text: note },
              });
            }
            continue;
          }
          // **The mark the CLI gives every injected frame** (#1543), read LAST
          // on purpose: every family that claims a reader-shaped frame it did
          // not write sits above this - the reminder, a skill's body, a
          // compaction's continuation, an image's caption - and each of those
          // frames carries the mark too, so a mark read earlier would steal
          // them from their own rows. What reaches here is what none of them
          // claimed: a skill's body arriving with neither the plumbing line
          // nor a matching heading, which rides the first call still waiting
          // for one - named by position the way the CLI injects it, right
          // after the call that loaded the skill. With no call waiting it
          // still draws, as a notice - never as the reader's own turn. Both
          // spellings are one mark - the live wire says `isMeta`, a reloaded
          // transcript re-synthesizes `isSynthetic` - and reading one renders
          // the same frame two ways after a reload.
          const body = stripped.trim();
          if (
            carried === null &&
            body !== '' &&
            (frame.isMeta === true || frame.isSynthetic === true)
          ) {
            if (attachSkillBody(null, body)) continue;
            // **A body, not a one-line notice** (the maintainer, 2026-12-04):
            // this is the one plain carrier allowed `pre-line`, because its
            // text is the whole skill body the CLI injected, and a plain
            // notice is otherwise trimmed to one line.
            push({
              kind: 'notice',
              key: keyOf(at, frame, blockAt),
              notice: { severity: 'info', text: body, multiline: true },
            });
            continue;
          }
          // A message forge's own machinery dispatched, which none of the
          // claims above took - a chase nudge, a browser warning, a kick -
          // draws as a work row of its own kind, never as the reader's:
          // nobody typed it. The id says so on both paths, so a reloaded row
          // draws what the live one did.
          if (isNudgeId(promptIdOf(frame, block))) {
            // Trimmed like every other machinery line: the row and its open
            // body carry the words, not the frame's edge newlines.
            pending.push({ tag: 'nudge', key: keyOf(at, frame, blockAt), text: stripped.trim() });
            continue;
          }
        }
        // **A text block with no words draws nothing.** The fold pushed a row
        // for every block it met, so an empty or whitespace-only one drew a
        // band of blank space the frame never carried - the reader's own block
        // took the `.mine` inset, a reply's a prose line of air (the
        // maintainer, 2026-12-04). A reader's empty block that carries a file
        // still draws: it is that file's only row.
        const carries = frame.type === 'user' && !tookFiles && files.length > 0;
        if (frame.type === 'user') {
          if (block.text.trim() !== '' || carries) {
            // A reader's own prompt opens a new turn, so a continuation block
            // still waiting belongs to the turn that just closed.
            drawOrphanProviderState();
            // The attachments ride the frame's first turn of words: a second
            // text block in the same frame is the same reader saying more, not
            // the same file sent twice.
            const note = noteOf(frame);
            push({
              kind: 'user',
              key: keyOf(at, frame, blockAt),
              text: block.text,
              files: tookFiles ? [] : files,
              ...(note === undefined ? {} : { note }),
            });
            tookFiles = true;
          }
        } else if (block.text.trim() !== '') {
          push({ kind: 'text', key: keyOf(at, frame, blockAt), text: block.text });
        }
        continue;
      }
      if (block.type === 'thinking' && typeof block.thinking === 'string') {
        // An empty one draws nothing, the way the view this client replaced
        // skipped it: the row's whole point is the words it carries.
        if (block.thinking.trim() !== '') {
          // Not `push`: a thought is commentary ON the work rather than a
          // separator between pieces of it, so nothing is flushed here. The
          // stretch stays whole across it, and the thought takes its place in
          // the arrival order like any other row.
          pending.push({ tag: 'thought', key: keyOf(at, frame, blockAt), text: block.thinking });
        }
        continue;
      }

      if (block.type === 'redacted_thinking') {
        // Provider continuation state, carried in its own assistant message
        // right before the tool call it continues (OpenRouter's deferred-tools
        // envelope). The fold holds it and anchors it to that call's row; a
        // block that never finds one draws a single line in its turn instead
        // (rule 25).
        if (providerState !== null) drawOrphanProviderState();
        providerState = {
          ...providerStateOf(block),
          key: keyOf(at, frame, blockAt),
        };
        continue;
      }

      if (block.type === 'queued_command') {
        const words = queuedText(block.prompt);
        // **An absorbed cron fire draws its block from this carrier too.**
        // The CLI records a prompt it pressed into a running turn as a
        // `queued_command` row under its own id, with the prompt's id in
        // `source_uuid`; the server attaches the schedule to that row, so
        // the reloaded row draws the cron row the live frame drew instead of
        // falling through to the reader's own turn.
        const cron = cronBlockOf(frame);
        if (cron !== null) {
          pending.push({
            tag: 'inbound',
            kind: 'cron',
            key: keyOf(at, frame, blockAt),
            title: cron.description ?? firstLine(words),
            body: words,
            elevated: false,
          });
          continue;
        }
        if (isCompletion(block, words)) {
          // A completion is a boundary this carrier passes too.
          drawOrphanProviderState();
          // **A copy the server forged draws nothing, whatever it says.** It
          // is the ending fact that already ended its call in the pass above
          // (`endingOwnsARow`); the CLI's own row is the copy that draws.
          if (!endingOwnsARow(frame)) continue;
          // The completion's QUEUED carrier, drawing the same info line the
          // text envelope draws above (#1680): it wakes a turn on its own, so
          // a turn woken by one must not read as prompted by nothing. With no
          // summary it falls through and draws as itself, the same rule-25
          // default the text carrier keeps. (The view this client replaced
          // dropped the kind outright; the client's own standard governs -
          // rule 24's freeze clause.)
          // Escapes stripped, and an empty summary read as absent: both the
          // text carrier's own parse (#1680's `taskNotificationOf`), so the
          // two carriers agree on what counts as a summary.
          const said = noticeFields(stripEscapes(words));
          if (said.summary !== null && said.summary !== '') {
            // The dispatch row is the finish row here too: the text and
            // queued carriers are one fact, and both read the same field.
            // The report the transcript hoisted beside its generated label is
            // the row's body; the label names the agent on the row (#3206).
            const ended = said.result !== null && said.result !== '' ? said.result : said.summary;
            const label = said.result !== null && said.result !== '' ? said.summary : null;
            const key = keyOf(at, frame, blockAt);
            if (said.call !== null && page.dispatches.has(said.call)) {
              suppressed.push({
                key,
                text: ended,
                label,
                status: said.status,
                agent: said.call,
              });
              continue;
            }
            // The same claim through this carrier's fields: when the ending's
            // words are the call row's own title, the row already says them.
            if (statedByCall(pending, said.call, said.summary)) continue;
            push({
              kind: 'notice',
              key,
              notice: endingNotice(
                ended,
                said.status,
                label,
                said.call,
                namesAnAgent(said.call, label),
              ),
            });
            continue;
          }
        }
        // **A queued prompt can be somebody else's words.** Half the queued
        // rows in this machine's transcripts are a peer envelope, and the
        // envelope is a row of its own rather than the reader's - the same
        // check the text arm above runs, for the same reason it runs it.
        const envelope = inbound(stripEscapes(words), self);
        if (envelope !== null) {
          if (envelope.kind === 'peer') {
            pending.push({
              tag: 'card',
              card: {
                ...envelope.card,
                id: envelope.card.id !== '' ? envelope.card.id : keyOf(at, frame, blockAt),
                key: occurrenceOf(envelope.card.id, at, frame, blockAt),
              },
            });
          } else if (envelope.kind === 'inbound') {
            pending.push({
              tag: 'inbound',
              kind: envelope.inbound,
              key: keyOf(at, frame, blockAt),
              title: envelope.title,
              body: envelope.body,
              elevated: envelope.elevated,
            });
          } else {
            push({ kind: 'notice', key: keyOf(at, frame, blockAt), notice: envelope.notice });
          }
          continue;
        }
        // The machinery's own words can ride this carrier too: a nudge the
        // CLI buffered mid-turn draws as the same work row its idle dispatch
        // draws, keyed by the prompt's own id off the block. Escapes stripped,
        // the way the text arm above strips them: one transform per row, or
        // the same words draw two ways depending on which carrier brought
        // them.
        // **The successor's brief draws the same by this carrier as by the
        // text one.** A brief written under the machinery's short prefix
        // (forge_nudge_<n>, before the brief minted under the procedure's
        // own) is the handoff procedure printed open, not an ordinary nudge
        // row. The guard needs the forge-minted id: a reader typing the same
        // words carries a forge_prompt_ or plain id and stays a user row.
        const carried = promptIdOf(frame, block);
        const procedure = stripEscapes(words);
        if (isProcedureId(carried) || (procedure.startsWith('HANDOFF - ') && isNudgeId(carried))) {
          pending.push({
            tag: 'procedure',
            key: keyOf(at, frame, blockAt),
            text: procedure,
            open: procedure.startsWith('HANDOFF - '),
          });
          continue;
        }
        if (isNudgeId(carried)) {
          pending.push({
            tag: 'nudge',
            key: keyOf(at, frame, blockAt),
            text: procedure,
          });
          continue;
        }
        // Otherwise it is a turn the reader took, so what the frame attached
        // rides it exactly as it rides one they typed - and a held
        // continuation belongs to the turn that just closed.
        drawOrphanProviderState();
        push({
          kind: 'user',
          key: keyOf(at, frame, blockAt),
          text: words,
          files: tookFiles ? [] : files,
        });
        tookFiles = true;
        continue;
      }

      if (block.type === 'tool_use' || block.type === 'server_tool_use') {
        const name = typeof block.name === 'string' ? block.name : 'tool';
        const id = typeof block.id === 'string' ? block.id : '';

        // **This call's own answer, not its id's last one.** The pass above
        // paired each result with the occurrence of the call before it, so a
        // repeated id answers each row with its own result - and a call with
        // no result of its own (a refusal is recorded, not answered) takes
        // nothing from a later call.
        const refused = id !== '' && refusals.has(id);
        const pair = results.get(`${at}#${blockAt}`);
        const result = pair?.result;
        const record = pair?.record;

        // A stop whose call the page holds draws as that call's own mark, in
        // the call's turn, rather than as a second row beside it. The block
        // cannot anchor to a call this row does not draw.
        if (name === 'TaskStop' && id !== '' && page.drawn.has(id)) {
          drawOrphanProviderState();
          continue;
        }

        const card = outbound(
          name,
          block.input,
          self,
          result,
          id !== '' ? id : keyOf(at, frame, blockAt),
        );
        if (card !== null) {
          // A card is a call's row, so the continuation block before the call
          // anchors to it exactly as it anchors to a call row.
          if (providerState !== null && frame.type === 'assistant') {
            card.providerState = { text: providerState.text, raw: providerState.raw };
            providerState = null;
          }
          pending.push({
            tag: 'card',
            // The row and the unit above it are both keyed by this name.
            card: { ...card, key: occurrenceOf(id, at, frame, blockAt) },
          });
          continue;
        }
        if (isQuestion(name)) {
          // The leaf is this call's own row wherever the card cannot carry it:
          // a record the page capped has no answers to read (#2374), a refusal
          // never ran, and a failure's words are the result's own.
          const ownLeaf = omittedRecord(record) !== null || refused || result?.is_error === true;
          // A question is settled once its own result lands or the turn
          // closes; until then the dock holds it.
          const settled = abandoned || result !== undefined;
          const card = questionCard(
            block.input,
            record,
            id !== '' ? `q-${occurrenceOf(id, at, frame, blockAt)}` : keyOf(at, frame, blockAt),
            settled && !ownLeaf,
          );
          if (card !== null) {
            // A question card is not the row a continuation anchors to, so
            // the held block draws its own line rather than riding a later
            // call it does not continue.
            drawOrphanProviderState();
            push(card);
            continue;
          }
          if (!settled && !ownLeaf) {
            // The question is still waiting and the dock is its row: drawing
            // a call here repeats the prompt the dock already holds. The
            // continuation still draws its line, and the dock is not the call
            // it continues.
            drawOrphanProviderState();
            continue;
          }
        }
        const leaf = leafOf(
          id,
          name,
          block.input,
          result,
          record,
          tasks.get(id),
          // A call the CLI refused on permission grounds is settled by that
          // refusal: no result frame follows it.
          abandoned || refused,
          page.settled.get(id) ?? null,
          refusals.get(id) ?? null,
          page.vaultAskPending,
        );
        // The continuation block that arrived right before this call anchors
        // here, where its state belongs: the row wears it as a chip and keeps
        // the block itself behind its raw control.
        if (providerState !== null && frame.type === 'assistant') {
          leaf.providerState = { text: providerState.text, raw: providerState.raw };
          providerState = null;
        }
        // Recorded before the row is pushed: whatever settles a call later,
        // this fold drew a row for it, and a refusal it names belongs here.
        if (id !== '') callRows.add(id);
        if (name.toLowerCase() === 'skill') {
          // A skill's body follows its call as a user frame; the claim is
          // recorded here, and the body attaches to this row when it arrives.
          const want = str(obj(block.input), 'skill');
          if (want !== null) skillCalls.push({ want, leaf });
        }
        pending.push({
          tag: 'call',
          // **The id alone does not name a row.** An engine can repeat a
          // tool_use id across calls, and two rows with one key stop the whole
          // turn drawing (Svelte's keyed each rejects the duplicate). The
          // frame and block are what make an occurrence unique, so a repeated
          // id takes them beside its own name.
          key: id !== '' ? `c-${occurrenceOf(id, at, frame, blockAt)}` : keyOf(at, frame, blockAt),
          leaf,
        });
        continue;
      }

      if (block.type === 'image' || block.type === 'document') {
        // Read by the frame rather than here: the attachment is part of the
        // turn the words above it opened, not a row of its own.
        continue;
      }
      // A result is drawn on the call's own row, so drawing it here would be
      // the same content twice. **Any other block type draws as itself**
      // rather than falling out of the loop unread (rule 25).
      if (block.type === 'tool_result') continue;
      const kind =
        typeof block.type === 'string' && block.type !== '' ? block.type : 'untyped block';
      push({
        kind: 'notice',
        key: keyOf(at, frame, blockAt),
        notice: provisional(
          kind,
          'info',
          `unhandled content block: ${kind}`,
          block,
          payloadFacts(block, BLOCK_PLUMBING),
        ),
      });
    }

    // A frame that attached something and said nothing is still a turn the
    // reader took, and the row draws what they sent rather than nothing.
    if (frame.type === 'user' && !tookFiles && files.length > 0) {
      push({ kind: 'user', key: keyOf(at, frame, 'files'), text: '', files });
    }
  }

  flushWork();
  // **A settled read closes a turn that never closed.** A transcript whose
  // turn has no result (a crash) still draws a continuation block that found
  // no call; the live walk waits for the turn's own boundary instead, so a
  // block arriving one frame before its call is not drawn twice.
  if (!live) drawOrphanProviderState();
  // **A turn with nothing else keeps its endings' markers.** The suppression
  // above is the dispatch-row rule; a page that later gains the dispatch can
  // take away the only line a held turn had, and an ending's words must not
  // be lost with it - the marker keeps the turn a row of the chat, and the
  // column's zero-row guard would otherwise drop the turn whole. A live turn
  // is not blank - its running report is its row - so only a settled fold
  // takes markers.
  if (units.length === 0 && suppressed.length > 0 && !(live && !sawResult)) {
    for (const held of suppressed) {
      push({
        kind: 'notice',
        key: held.key,
        notice: endingNotice(
          held.text,
          held.status,
          held.label,
          held.agent,
          namesAnAgent(held.agent, held.label),
        ),
      });
    }
  }
  // A live turn that has not settled draws its own row from what its frames
  // already carry: the stamps give the span so far, the assistant messages'
  // usage gives the token side, the counter frames give thinking. The
  // cumulative cost is settle-only, so the row has no segment for it until
  // the Result lands.
  if (live && !sawResult) {
    const held = liveUsage();
    units.splice(reportPlace(), 0, {
      kind: 'report',
      key: 'live-report',
      info: {
        running: true,
        failed: false,
        duration_ms: spanMs(startedAt, endedAt),
        api_ms: null,
        ended_at_utc: endedAt,
        model,
        thinking_tokens: thinking,
        input_tokens: held === null ? null : held.input,
        output_tokens: held === null ? null : held.output,
        cache_read_tokens: held === null ? null : held.read,
        cache_written_tokens: held === null ? null : held.written,
        session_cost_usd: null,
      },
    });
  }
  return units;
}

/** The wall clock between two stamps, or null when either is not a time. */
function spanMs(start: string | null, end: string | null): number | null {
  return spanOf(start === null ? null : Date.parse(start), end === null ? null : Date.parse(end));
}

/** The wall clock between two instants, or null when either is not a time. */
function spanOf(from: number | null, to: number | null): number | null {
  if (from === null || to === null || !Number.isFinite(from) || !Number.isFinite(to)) return null;
  return Math.max(0, to - from);
}

/**
 * A turn's fold, carried between frames, so a frame that changes nothing
 * already folded does not re-read the turn.
 *
 * **A live turn's frames EXTEND one array** - the store grows it as
 * `[...target.messages, message]` - so the fold of the grown turn differs from
 * the fold of it before only where the new frames make it differ. A frame that
 * makes it differ nowhere draws nothing and writes state no other frame reads,
 * and this memo reapplies the one thing such a frame does touch: the running
 * row's own figures. `thinking_tokens` is that frame almost exclusively, and
 * the counter storm is thousands of them per turn (#1643), so the whole-turn
 * fold they used to force per append is what this carries across.
 *
 * **Anything else takes the whole fold**, which is the only thing that knows
 * how to re-read what a `tool_result`, a task report or a failing frame
 * changed above it. A fold is keyed by the turn's FIRST frame - the one part
 * of the array every append preserves - so the memo goes with the turn, and a
 * miss is always correct: it folds and memoizes afresh.
 *
 * The memo also serves the SECOND reader of one fold: the column folds the
 * newest turn for the running row while the turn itself folds for its rows, so
 * one of the two is answered from here rather than folding the turn again.
 */
interface TurnMemo {
  /** The array this memo folded; the next call's must extend it. */
  messages: readonly unknown[];
  self: Self | null;
  live: boolean;
  ended: boolean;
  /** The page facts this memo folded with, compared by value below. */
  facts: PageFacts;
  /** The fold this memo holds. */
  units: Unit[];
  /** The running row this fold drew, when it drew one, whose figures move. */
  report: TurnInfo | null;
  /**
   * Where the running row sits in `units`, or -1 when the fold drew none.
   *
   * **Not the tail**, which is what it used to be: a message that arrived
   * after the assistant's last output draws below the row, so a carry that
   * replaced the last unit would rewrite the message and leave two rows on one
   * key.
   */
  reportAt: number;
  /** The instant the running row's own span is measured from, in ms. */
  startedMs: number | null;
}

const memos = new WeakMap<object, TurnMemo>();

/**
 * Whether two pages' facts say the same thing.
 *
 * **By value, not by identity.** The facts are re-derived from the held turns
 * on every arriving frame, and a fresh object with the same content must not
 * cost a re-fold of every turn on screen - which is what identity would do to
 * every turn for as long as any fact is on the page.
 */
export function sameFacts(a: PageFacts, b: PageFacts): boolean {
  if (a === b) return true;
  if (a.vaultAskPending !== b.vaultAskPending) return false;
  if (
    a.settled.size !== b.settled.size ||
    a.drawn.size !== b.drawn.size ||
    a.dispatches.size !== b.dispatches.size ||
    a.vaultCalls.size !== b.vaultCalls.size
  ) {
    return false;
  }
  for (const [call, task] of a.settled) {
    if (b.settled.get(call) !== task) return false;
  }
  for (const stop of a.drawn) {
    if (!b.drawn.has(stop)) return false;
  }
  for (const call of a.dispatches) {
    if (!b.dispatches.has(call)) return false;
  }
  for (const call of a.vaultCalls) {
    if (!b.vaultCalls.has(call)) return false;
  }
  return true;
}

/**
 * Keep one `PageFacts` object while its content holds.
 *
 * **The memo reads facts by identity first**, and `pageFactsOf` builds a
 * fresh object whenever any fact is on the page - so without this an
 * unchanged turn would pay the by-value set walk on every arriving frame.
 * Reuse the previous object while the content is the same; a real change is
 * a new object and is meant to reach the memo.
 */
export function heldFacts(previous: PageFacts, next: PageFacts): PageFacts {
  return sameFacts(previous, next) ? previous : next;
}

/**
 * The page-fact keys one frame can be read by: a call it makes or answers,
 * and any call a task notice among its words names. The fold reads the page
 * facts only by call id (`dispatches.has`, `drawn.has`, `settled.get`).
 */
function addFactIds(ids: Set<string>, frame: unknown): void {
  if (isDispatched(frame)) return;
  const held = frame as Frame | null;
  if (held === null || typeof held !== 'object') return;
  if (held.type === 'assistant' || held.type === 'user') {
    for (const block of blocksOf(held.message?.content)) {
      const field = block as {
        type?: unknown;
        id?: unknown;
        tool_use_id?: unknown;
        text?: unknown;
        prompt?: unknown;
      };
      if (
        (field.type === 'tool_use' || field.type === 'server_tool_use') &&
        typeof field.id === 'string'
      ) {
        ids.add(field.id);
        continue;
      }
      if (
        (field.type === 'tool_result' || field.type === 'server_tool_result') &&
        typeof field.tool_use_id === 'string'
      ) {
        ids.add(field.tool_use_id);
        continue;
      }
      const words =
        field.type === 'text' && typeof field.text === 'string'
          ? field.text
          : field.type === 'queued_command' && field.prompt !== undefined
            ? typeof field.prompt === 'string'
              ? field.prompt
              : JSON.stringify(field.prompt)
            : null;
      if (words === null) continue;
      for (const match of words.matchAll(/<tool-use-id>([^<]+)<\/tool-use-id>/g)) {
        const call = match[1]?.trim();
        if (call !== undefined && call !== '') ids.add(call);
      }
    }
    return;
  }
  if (held.type === 'system') {
    const call = (held as { tool_use_id?: unknown }).tool_use_id;
    if (typeof call === 'string' && call !== '') ids.add(call);
  }
}

/**
 * Whether this turn reads the page facts the same way in `facts` as in the
 * memo's.
 *
 * **Most turns read no fact that moved.** A dispatch opening or a stop
 * settling changes the page facts for the calls it names; a turn naming none
 * of them folds to the same units, so only the turns holding a changed id
 * fold afresh.
 */
function sameTurnFacts(
  memo: TurnMemo,
  turn: { messages: readonly unknown[] },
  facts: PageFacts,
): boolean {
  if (memo.facts === facts) return true;
  const ids = carriedValue(turn, 'fact-ids', () => new Set<string>(), addFactIds);
  if (memo.facts.vaultAskPending !== facts.vaultAskPending) {
    // Only a turn naming a vault call reads the pending-ask fact, so a flip
    // leaves every other turn's fold in place.
    let vault = false;
    for (const id of ids) {
      if (facts.vaultCalls.has(id) || memo.facts.vaultCalls.has(id)) {
        vault = true;
        break;
      }
    }
    if (vault) return false;
  }
  for (const id of ids) {
    if (memo.facts.settled.get(id) !== facts.settled.get(id)) return false;
    if (memo.facts.drawn.has(id) !== facts.drawn.has(id)) return false;
    if (memo.facts.dispatches.has(id) !== facts.dispatches.has(id)) return false;
  }
  return true;
}

/**
 * Whether `next` is `held` with frames appended, which is an append's growth.
 *
 * One element, not a walk of the prefix: the cost this serves would not
 * survive an O(turn) check per frame. The probe is sound because of where
 * growth comes from - the store's append grows a live turn as
 * `[...target.messages, message]` (`conversation.ts`), and every other
 * producer hands over wire objects the held array does not share.
 */
function extendsFrom(held: readonly unknown[], next: readonly unknown[]): boolean {
  return (
    next.length >= held.length && held.length > 0 && held[held.length - 1] === next[held.length - 1]
  );
}

/** A value read off one turn's frames, and the array it was read from. */
interface CarriedValue<T> {
  messages: readonly unknown[];
  /**
   * How many of `messages` the value was folded from.
   *
   * Kept beside the array rather than read off it, because a frame pushed into
   * the array in place grows the stored array too: the length test would then
   * see the new length twice and answer "nothing changed", leaving the pushed
   * frame out of the value for good.
   */
  folded: number;
  value: T;
}

/**
 * Whether `next` is `held` with frames appended to it.
 *
 * **The seam test alone is not enough here.** It reads the frame at the seam
 * index and nothing between, so two arrays sharing the frame that opened the
 * turn and the frame at that index would read as one array - and this carry
 * answers whether a row is drawn or dropped, where the fold's own memo only
 * decides what a row is redrawn as. So an array of the SAME length is answered
 * only where it IS the array, and a longer one is taken on the seam.
 *
 * The growth arm is sound for the reason the fold's is: a turn's frames are
 * only ever appended to (`conversation.ts` grows a turn as
 * `[...messages, frame]`), and every other array the store builds is a fresh
 * array or a prefix-preserving filter of one. The seam test cannot tell an
 * insert-then-append from an append; no producer in the store does the former,
 * and one that did would be misread as growth - which costs a stale row, not
 * a crash.
 */
function grewFrom(held: CarriedValue<unknown>, next: readonly unknown[]): boolean {
  // A shorter array than the one folded is a cut, not a growth - including
  // when it is the same array shrunk in place, which the seam test would
  // otherwise read as an append of nothing.
  if (next.length < held.folded) return false;
  if (next.length === held.folded) return next === held.messages;
  return extendsFrom(held.messages, next);
}

/**
 * How many carried readers one turn keeps.
 *
 * A dispatch row's timeline carries a kind of its own per opened row, and a
 * page loads every turn the reader has scrolled to - uncapped, a long-lived
 * seat with many rows opened over its life keeps an entry per row per turn
 * forever.
 *
 * **The budget is above what a live page holds**, because a cap under the live
 * set thrashes: every read that misses inserts at the end and evicts the next
 * reader, so all of them re-fold the turn on every frame. A turn carries the
 * conversation's own kinds (`uuid` on every arriving frame, `result` on the
 * newest, `dispatch` from the subagents list) plus one per open dispatch row:
 * those three and fourteen open rows fit, with room for seven more. Recency is
 * refreshed on a hit AND on a miss, so eviction takes the coldest reader - a
 * closed row's kind - and never one that is being read every frame.
 */
const CARRIED_PER_TURN = 24;

/**
 * The values read off the same turn, by what each of them reads.
 *
 * Keyed on the frame that OPENED the turn, the one part of its array every
 * append preserves - the same key and the same growth test the fold's memo
 * uses, and for the same reason: a turn of M frames asked once per arriving
 * frame is an O(M) walk per frame.
 */
const carried = new WeakMap<object, Map<string, CarriedValue<unknown>>>();

/**
 * A value read off one turn's frames, carried as the turn grows.
 *
 * `kind` separates the readers of the same turn - a turn is asked for its
 * frame ids, for whether it holds the frame it ends on, and for the calls it
 * dispatched - and `seed` builds the value on a miss. `add` folds one frame
 * into it, so the carry is extended by the frames the turn gained rather than
 * walked again.
 *
 * **The value is the carry's own and is extended in place**, so a caller that
 * keeps it across frames must take a copy. A miss is always correct: the value
 * is built afresh from whatever the array holds.
 */
export function carriedValue<T>(
  turn: { messages: readonly unknown[] },
  kind: string,
  seed: () => T,
  add: (held: T, frame: unknown) => void,
): T {
  const messages = turn.messages;
  const head = messages[0];
  const keyed = head !== null && typeof head === 'object' ? carried.get(head) : undefined;
  const held = keyed?.get(kind) as CarriedValue<T> | undefined;
  if (held !== undefined && grewFrom(held, messages)) {
    for (const frame of messages.slice(held.folded)) add(held.value, frame);
    held.messages = messages;
    held.folded = messages.length;
    // A reader used this frame is not the coldest: eviction reads this order.
    keyed?.delete(kind);
    keyed?.set(kind, held);
    return held.value;
  }
  const value = seed();
  for (const frame of messages) add(value, frame);
  if (head !== null && typeof head === 'object') {
    let byKind = keyed;
    if (byKind === undefined) {
      byKind = new Map();
      carried.set(head, byKind);
    }
    // A miss refreshes recency too: its kind may be held from an earlier
    // array, and `set` alone would leave it where that array was inserted.
    byKind.delete(kind);
    byKind.set(kind, { messages, folded: messages.length, value });
    while (byKind.size > CARRIED_PER_TURN) {
      const oldest = byKind.keys().next();
      if (oldest.done === true) break;
      byKind.delete(oldest.value);
    }
  }
  return value;
}

/**
 * Whether a frame carries nothing another frame has to be re-read for.
 *
 * A `system` frame the fold draws nothing with and that is not one of the task
 * reports - those write the fact a call row above them reads. The draw is
 * asked of the fold itself rather than assumed from the subtype, so a frame a
 * later fold learns to draw stops being inert by that same fold.
 */
function carriesNothing(frame: unknown): boolean {
  const held = frame as Frame | null;
  if (held === null || typeof held !== 'object' || held.type !== 'system') return false;
  if (
    held.subtype === 'task_started' ||
    held.subtype === 'task_updated' ||
    held.subtype === 'task_notification'
  ) {
    return false;
  }
  return fold([frame]).length === 0;
}

/**
 * The first stamp a turn carries, as the fold keeps it: the one its span is
 * measured from, parsed once here so the carry never has to re-derive it.
 *
 * `NaN` for a stamp that will not parse, which the fold's own span reads the
 * same way - it keeps the string and every span that starts there is null.
 *
 * **A dispatched frame's stamp is not the turn's**, the same rule both of the
 * fold's passes keep - and one can LEAD the array: a frame that draws nothing
 * and finds no turn to join waits in the store and rides ahead of whatever
 * opens the next turn (`conversation.ts`'s `unturned`).
 */
function firstStampMs(messages: readonly unknown[]): number | null {
  for (const frame of messages as Frame[]) {
    if (isDispatched(frame)) continue;
    if (typeof frame.timestamp === 'string' && frame.timestamp !== '') {
      return Date.parse(frame.timestamp);
    }
  }
  return null;
}

/**
 * The running row after frames that carry nothing, from the figures the memo
 * holds: what the fold would compute for the same input.
 *
 * It is the only row such a frame moves - the counters and the row's own
 * stamps - and the fold's running row carries both, so the work is the row
 * rather than the turn.
 */
function advance(memo: TurnMemo, tail: readonly Frame[]): Unit[] {
  if (memo.report === null || memo.reportAt < 0) return memo.units;
  const held = memo.report;
  let thinking = held.thinking_tokens;
  let endedAt = held.ended_at_utc;
  let endedMs = endedAt === null ? null : Date.parse(endedAt);
  for (const frame of tail) {
    // A dispatched agent's frames are the SUBAGENTS surface's, and the fold
    // skips them whole - their stamps and their counters are not the turn's.
    if (isDispatched(frame)) continue;
    if (typeof frame.timestamp === 'string' && frame.timestamp !== '') {
      // The fold's `startedAt ??= frame.timestamp`: the span starts at the
      // turn's first stamp, whichever frame that turns out to be.
      memo.startedMs ??= Date.parse(frame.timestamp);
      endedAt = frame.timestamp;
      endedMs = Date.parse(frame.timestamp);
    }
    if (frame.subtype === 'thinking_tokens' && typeof frame.estimated_tokens_delta === 'number') {
      thinking = (thinking ?? 0) + frame.estimated_tokens_delta;
    }
  }
  const info: TurnInfo = {
    ...held,
    thinking_tokens: thinking,
    ended_at_utc: endedAt,
    duration_ms: spanOf(memo.startedMs, endedMs),
  };
  memo.report = info;
  memo.units = [
    ...memo.units.slice(0, memo.reportAt),
    { kind: 'report', key: 'live-report', info },
    ...memo.units.slice(memo.reportAt + 1),
  ];
  return memo.units;
}

/** The memo a fold of `messages` leaves behind. */
function memoOf(
  messages: readonly unknown[],
  units: Unit[],
  self: Self | null,
  live: boolean,
  ended: boolean,
  facts: PageFacts,
): TurnMemo {
  const reportAt = units.findIndex((unit) => unit.kind === 'report' && unit.key === 'live-report');
  const running = units[reportAt];
  const report = running !== undefined && running.kind === 'report' ? running.info : null;
  return {
    messages,
    self,
    live,
    ended,
    facts,
    units,
    report,
    reportAt,
    // Scanned rather than recovered from the running row's own span: the row
    // carries the span it was drawn with, but not the instant it started, and
    // a span at the fold's clamp to zero cannot be told from a forward one.
    startedMs: firstStampMs(messages),
  };
}

/**
 * The fold of one turn, carried between frames: see [`TurnMemo`].
 *
 * A turn that did not grow since the last fold, folded with the same seat, the
 * same running facts and the same page facts, is answered from the memo as it
 * stands.
 */
export function turnFold(
  turn: { messages: readonly unknown[] },
  self: Self | null,
  live: boolean,
  ended: boolean,
  facts: PageFacts = NO_FACTS,
): Unit[] {
  const messages = turn.messages;
  const head = messages[0];
  const memo = head !== null && typeof head === 'object' ? memos.get(head) : undefined;
  if (
    memo !== undefined &&
    memo.self === self &&
    memo.live === live &&
    memo.ended === ended &&
    sameTurnFacts(memo, turn, facts) &&
    extendsFrom(memo.messages, messages)
  ) {
    // The memo now holds this publish's identity for the facts, so the next
    // hit compares them as one object rather than walking the sets again.
    memo.facts = facts;
    // **An unchanged turn is one frame list, not a copy of it.** The common
    // memo hit is an equal-length array (the turn's own, or the same turn
    // re-published), and slicing it to an empty tail would allocate once per
    // turn per publish for nothing.
    if (messages.length === memo.messages.length) {
      memo.messages = messages;
      return memo.units;
    }
    const tail = messages.slice(memo.messages.length) as Frame[];
    if (tail.every(carriesNothing)) {
      const units = advance(memo, tail);
      memo.messages = messages;
      return units;
    }
  }
  const units = fold(messages, self, live, ended, facts);
  if (head !== null && typeof head === 'object') {
    memos.set(head, memoOf(messages, units, self, live, ended, facts));
  }
  return units;
}
