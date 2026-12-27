/**
 * What the core sends the composer, narrowed once at the boundary.
 *
 * `crates/forge-server/src/transport/wire.rs` is the sender: `composer` carries
 * the machine turn, and `pending_asks` carries the prompts the seat is holding.
 * The take and the notice are NOT on the record - a take belongs to
 * the connection that started it - so this client builds them from its own
 * take's updates, which no other connection receives. Everything here is a
 * narrowing rather than a decision about how any of it looks - the gather into
 * what the markup wants is `view.ts`.
 */

import { bindFrom, modeFrom, type Bind, type Mode } from './dictate-key';
import { FALLBACK_FLOOR_DB } from './meter';
import { machineFrom, type MachineTurn } from '../session/wire';

/** What a take is doing, as `Phase` serialises. */
export type TakePhase = 'recording' | 'transcribing';

/** A take in flight, as its row draws it. */
export interface Take {
  phase: TakePhase;
  /** Newest reading last, each the peak over the window since the previous. */
  levels: number[];
  peakDb: number;
  /** Settled segments, and their total once the take closed. */
  progress: { done: number; total: number | null };
  /** How long the take has run, which `Instant` cannot carry across. */
  elapsedMs: number;
  /** The floor of this take's meter, which its readings are measured against. */
  floorDb: number;
  /**
   * The take's own number, which tells a landing the record re-handing from
   * a newer take's. Absent from a server older than the field.
   */
  generation?: number;
}

/**
 * A page that takes typing with a take of its own: the name the take carries
 * and the record hands back. A closed set, because a value this client does
 * not know is one no surface can own.
 */
const SURFACES = ['composer', 'review', 'files', 'doc', 'share', 'board', 'terminal'] as const;
export type Surface = (typeof SURFACES)[number];

/**
 * The surface off the wire, or `null` for one this client does not know.
 *
 * **An unknown name reads as absent, not as itself** - the old-server rule:
 * the arm decides a live landing and the seat's carried words reach the
 * composer. Refusing it everywhere would lose the words to a newer client's
 * name this build cannot place.
 */
export function surfaceFrom(value: unknown): Surface | null {
  const name = text(value);
  return SURFACES.find((known): known is Surface => known === name) ?? null;
}

/**
 * A notice as the record carries it.
 *
 * `generation` is the take's own number, kept where the wire sends one: two
 * notices with the same words are the same notice only when it matches, which
 * is what tells a landing the record re-hands from a take that spoke the same
 * words again (the landing memory's own discriminator, `landing.ts`).
 */
export type Notice =
  | {
      kind: 'landed';
      text: string;
      truncated: boolean;
      generation?: number;
      carried?: true;
      /**
       * The surface whose own capture began the take. A landed take belongs
       * to the surface that started it, so another surface places nothing.
       * Absent from a server older than the field (or naming a surface this
       * build does not know), where the arm decides a live landing and each
       * page's own guard decides a carried one, as they did before.
       */
      surface?: Surface;
    }
  | { kind: 'line'; tone: string; text: string; generation?: number };

/** What the seat's composer is doing, which a client cannot reconstruct. */
export interface ComposerState {
  take: Take | null;
  notice: Notice | null;
  /** The machine turn the wire names, or null when it names none. */
  machine: MachineTurn | null;
  /**
   * The CLI's own compaction, kept beside `machine` because a handoff
   * outranks it on the wire - and a handoff ending must not hand the box
   * back under one. Read through {@link machineInForce}, never directly.
   */
  compacting: boolean;
  /** The push-to-talk key `forge.toml` configured, which is the one honoured. */
  bind: Bind;
  /** How a press of that key maps onto a take, from the same section. */
  mode: Mode;
}

/** One option a permission offers, with the action only the core may build on. */
export interface PermissionOption {
  optionId: string;
  name: string;
  /** What the option means, which its row draws as an icon. */
  kind: 'allow' | 'deny' | 'edit' | 'notes';
  /** The dispatch routing the core set for it, echoed back untouched. */
  action: Record<string, unknown>;
}

/** A permission as the core offers it. */
export interface PermissionRequest {
  toolId: string;
  /** The CLI's own name for the call, falling back to the tool's title. */
  title: string;
  /** What the call is about: a command, a path or a URL. */
  subject: string;
  /** The CLI's reason for asking, which the dock leads with when it has one. */
  reason: string | null;
  description: string | null;
  options: PermissionOption[];
}

/** One option a question offers. */
interface QuestionOption {
  optionId: string;
  label: string;
  /** What choosing it means, which the row draws dim under the label. */
  description: string | null;
  /** What it would do, shown for the marked row while the reader decides. */
  preview: string | null;
}

/** A question as the core offers it. */
export interface QuestionRequest {
  toolId: string;
  header: string;
  question: string;
  /** Whether more than one option can be answered with, which the rows toggle on. */
  multiSelect: boolean;
  options: QuestionOption[];
  /** Which question this is, and how many the call asks. */
  index: number;
  total: number;
}

/**
 * What a held Slack draft would do, which its card's verbs follow. The tool
 * alone cannot tell an edit from a delete.
 */
const SLACK_OPERATIONS = ['post', 'edit', 'delete', 'react', 'unreact', 'upload'] as const;
/**
 * A held draft's operation as the card reads it. `unknown` is this client's
 * own: a value from a newer server draws neutral verbs rather than borrowing a
 * post's, which could approve an act the value does not name.
 */
export type SlackOperation = (typeof SLACK_OPERATIONS)[number] | 'unknown';

/**
 * The thread a held draft replies into, named core-side: the parent's author
 * and one line of its text, so the card does not ask the reader to read a ts.
 */
export interface SlackThreadName {
  author: string;
  excerpt: string;
}

/**
 * A person a held draft tags. `name` is null when the lookup failed, and the
 * card then draws the id rather than inventing one.
 */
export interface SlackPerson {
  id: string;
  name: string | null;
}

/** A held Slack draft: what is waiting, and what it would send. */
export interface SlackDraft {
  /** The draft's own id, which is what an answer is addressed by. */
  id: string;
  workspace: string;
  conversationLabel: string;
  /**
   * What the timestamp is depends on the operation: for a post or an
   * upload it is the thread it replies into (absent on a root), and for an
   * edit, delete, react or unreact it is the target MESSAGE's own ts.
   */
  threadTs: string | null;
  text: string;
  operation: SlackOperation;
  /**
   * The thread named for the card. Null on a root message, and null when the
   * core could not read the parent: the card then names it only as a thread.
   */
  thread: SlackThreadName | null;
  /** Every person the text tags, in order; an unresolved name keeps its id. */
  tagged: SlackPerson[];
}

/** A browser hand-off: a session asking the person to act in a browser tab. */
export interface BrowserHandOff {
  /** The hand-off's own id, which is what an answer is addressed by. */
  id: string;
  /** What the session needs done, in its own words - shown verbatim. */
  reason: string;
  /**
   * The tab the person should see, from the asking session's own tabs; null
   * when the frame named none this page can read, which opens the seat's own.
   */
  tab: number | null;
  /**
   * The page's CDP target id. **Open resolves this, not the number**: a tab
   * number names a different tab after a host replacement.
   */
  target: string | null;
}

/** One key's change in a held configuration write. */
export interface SettingsWriteChange {
  /** The concrete catalogue path, or the account entry path for a removal. */
  key: string;
  /**
   * The value the key stands at now; `null` when it is unset. On a removal it
   * is the removed account's record with `token` and the gateway credential
   * env keys masked.
   */
  current: unknown;
  /** The value the change would leave; `null` when it clears the key or removes the entry. */
  proposed: unknown;
  /** Whether the change clears the key; with `removed`, the whole entry is removed. */
  unset: boolean;
  /** Whether the change removes a whole entry rather than clearing one key. */
  removed: boolean;
}

/**
 * A held configuration write: every key it would change, and what each holds
 * now. One card is one save - a section's mutually required keys ride it
 * together, because neither half could land alone.
 */
export interface SettingsWriteAsk {
  /** The write's own id, which is what an answer is addressed by. */
  id: string;
  /** The keys the one write changes, in the caller's order. */
  edits: SettingsWriteChange[];
}

/**
 * One attachment a held vault call names, as its card draws it: the file and
 * its size, and the attachment a replace would remove. The bytes never ride
 * the draft.
 */
export interface VaultAttachment {
  name: string;
  /** The file's size in bytes, as the card draws it. */
  size: number;
  /** The attachment id a replace would remove, when the call replaces one. */
  replaces: string | null;
}

/**
 * A held vault call, as the core sends it.
 *
 * **No secret value is a field here.** The draft carries only what a card
 * draws - the tool, the item, the field being revealed or changed, a masked
 * diff, and an attachment's name and size - so nothing this client narrows
 * can put a value on screen. The value itself reaches the tool's own result
 * after an approval.
 */
export interface VaultDraft {
  /** The call's own id, which is what an answer is addressed by. */
  id: string;
  /** The MCP tool the call names, drawn as its wire spelling. */
  tool: string;
  /** The one-line summary the core wrote for the card. */
  summary: string;
  /** The item the call reads or changes, when it names one. */
  itemId: string | null;
  /** The item's name, so the card names what it is about without a second read. */
  itemName: string | null;
  /** The field a reveal names, or the field set a change touches. */
  field: string | null;
  /** Where a reveal's plaintext will land, so the card names it before the write. */
  destination: string | null;
  /** A diff with every secret value masked, when the call changes fields. */
  maskedDiff: string | null;
  /** The attachment a call gets or puts, when it names one. */
  attachment: VaultAttachment | null;
  /** Whether the shared session is locked as this card is drawn. */
  needsUnlock: boolean;
}

/**
 * One action inside a held vault batch, as its card draws it: the same draw
 * facts a single [`VaultDraft`] carries, without its own id or unlock stamp.
 */
export interface VaultBatchItem {
  /** The MCP tool the action names, which the card draws with its human verb. */
  tool: string;
  /** The one-line summary the core wrote for the row. */
  summary: string;
  /** The item the action reads or changes, when it names one. */
  itemId: string | null;
  /** The item's name, so the row names what it is about without a second read. */
  itemName: string | null;
  /** The field a reveal names, or the field set a change touches. */
  field: string | null;
  /** Where a reveal's plaintext will land, so the row names it before the write. */
  destination: string | null;
  /** A diff with every secret value masked, when the action changes fields. */
  maskedDiff: string | null;
  /** The attachment an action gets or puts, when it names one. */
  attachment: VaultAttachment | null;
}

/**
 * A held batch of vault actions, as the core sends it: one id an answer is
 * addressed by, the headline the card draws, the actions in the agent's order,
 * and the live lock stamp. **No secret value is a field here** for the same
 * reason as [`VaultDraft`].
 */
export interface VaultBatchDraft {
  /** The batch's own id, which is what an answer is addressed by. */
  id: string;
  /** The headline the card draws: the count line, or a failure sentence. */
  summary: string;
  /** The actions in the agent's order, as the card lists them. */
  actions: VaultBatchItem[];
  /** Whether the shared session is locked as this card is drawn. */
  needsUnlock: boolean;
}

/** A document hand-off: a session offering the person a document to open. */
export interface DocumentHandOff {
  /** The hand-off's own id, which is what an answer is addressed by. */
  id: string;
  /** The resolved path the viewer opens at. */
  path: string;
  /** Whether the reader can leave review comments on it. */
  reviewable: boolean;
  /** What the session needs done, in its own words - shown verbatim. */
  reason: string;
}

/** A terminal hand-off: a session asking the person to type into the seat's
 *  terminal before it can carry on. */
export interface TerminalHandOff {
  /** The hand-off's own id, which is what an answer is addressed by. */
  id: string;
  /** What the session needs done, in its own words - shown verbatim. */
  reason: string;
  /** The terminal the person should see. */
  terminal: number | null;
}

/** The prompt the seat is parked on. */
export type Ask =
  | { kind: 'permission'; request: PermissionRequest }
  | { kind: 'question'; request: QuestionRequest }
  /** A held Slack post, which the dock draws with its preview and verbs. */
  | { kind: 'slack_draft'; request: SlackDraft }
  | { kind: 'browser_hand_off'; request: BrowserHandOff }
  | { kind: 'terminal_hand_off'; request: TerminalHandOff }
  | { kind: 'document_hand_off'; request: DocumentHandOff }
  | { kind: 'settings_write'; request: SettingsWriteAsk }
  | { kind: 'vault'; request: VaultDraft }
  | { kind: 'vault_batch'; request: VaultBatchDraft };

const OPTION_KINDS: PermissionOption['kind'][] = ['allow', 'deny', 'edit', 'notes'];
const PHASES: TakePhase[] = ['recording', 'transcribing'];

function record(value: unknown): Record<string, unknown> {
  return value !== null && typeof value === 'object' ? (value as Record<string, unknown>) : {};
}

function text(value: unknown): string | null {
  return typeof value === 'string' ? value : null;
}

function line(value: unknown): string | null {
  const held = text(value);
  return held !== null && held.trim() !== '' ? held : null;
}

function number(value: unknown): number | null {
  return typeof value === 'number' && Number.isFinite(value) ? value : null;
}

/** One of `known`, or the least-alarming member when the value is one this client is older than. */
function narrow<T extends string>(value: unknown, known: readonly T[], fallback: T): T {
  return typeof value === 'string' && (known as readonly string[]).includes(value)
    ? (value as T)
    : fallback;
}

/** The composer's state as the record carries it. */
export function composerFrom(value: unknown): ComposerState {
  const held = record(value);
  return {
    take: takeFrom(held['take']),
    notice: noticeFrom(held['notice']),
    machine: machineFrom(held),
    // Derived from the same reading, so a stale old key cannot resurrect a
    // compaction a v16 record has already ended.
    compacting: machineFrom(held) === 'compacting',
    bind: bindFrom(held['bind']),
    mode: modeFrom(held['mode']),
  };
}

function takeFrom(value: unknown): Take | null {
  if (value === null || value === undefined) return null;
  const held = record(value);
  const progress = Array.isArray(held['progress']) ? held['progress'] : [];
  const generation = number(held['generation']);
  return {
    phase: narrow(held['phase'], PHASES, 'recording'),
    levels: Array.isArray(held['levels'])
      ? held['levels'].filter((level): level is number => typeof level === 'number')
      : [],
    peakDb: number(held['peak_db']) ?? 0,
    progress: { done: number(progress[0]) ?? 0, total: number(progress[1]) },
    elapsedMs: number(held['elapsed_ms']) ?? 0,
    floorDb: number(held['floor_db']) ?? FALLBACK_FLOOR_DB,
    ...(generation === null ? {} : { generation }),
  };
}

function noticeFrom(value: unknown): Notice | null {
  if (value === null || value === undefined) return null;
  const held = record(value);
  const text_ = text(held['text']) ?? '';
  const generation = number(held['generation']);
  const kept = generation === null ? {} : { generation };
  if (held['kind'] === 'landed') {
    // `carried` marks the record's own re-hand of a landing nobody has sent
    // (#1360): the same words a live landing carries, but any page may place
    // them, because the page that dictated is not necessarily this one.
    const carried = held['carried'] === true ? ({ carried: true } as const) : {};
    const surface = surfaceFrom(held['surface']);
    return {
      kind: 'landed',
      text: text_,
      truncated: held['truncated'] === true,
      ...kept,
      ...carried,
      ...(surface === null ? {} : { surface }),
    };
  }
  return { kind: 'line', tone: text(held['tone']) ?? 'q', text: text_, ...kept };
}

/** The prompt the seat is parked on, or `null` when nothing waits. */
export function askFrom(value: unknown): Ask | null {
  if (value === null || value === undefined) return null;
  const held = record(value);
  const request = held['request'];
  switch (held['kind']) {
    case 'permission':
      return permissionFrom(request);
    case 'question':
      return questionFrom(request);
    case 'slack_draft':
      return slackFrom(request);
    case 'browser_hand_off':
      return browserHandOffFrom(request);
    case 'terminal_hand_off':
      return terminalHandOffFrom(request);
    case 'document_hand_off':
      return documentHandOffFrom(request);
    case 'settings_write':
      return settingsWriteFrom(request);
    case 'vault':
      return vaultFrom(request);
    case 'vault_batch':
      return vaultBatchFrom(request);
    default:
      return null;
  }
}

function permissionFrom(value: unknown): Ask | null {
  const held = record(value);
  const call = record(held['tool_call']);
  const display = record(held['display']);
  const options = Array.isArray(held['options']) ? held['options'] : [];
  return {
    kind: 'permission',
    request: {
      toolId: text(call['tool_call_id']) ?? '',
      title: line(display['display_name']) ?? line(display['title']) ?? text(call['title']) ?? '',
      subject: subjectOf(call['raw_input']),
      reason: line(display['decision_reason']),
      description: line(display['description']),
      options: options.map((option) => {
        const row = record(option);
        return {
          optionId: text(row['option_id']) ?? '',
          name: text(row['name']) ?? '',
          kind: narrow(row['kind'], OPTION_KINDS, 'notes'),
          action: record(row['action']),
        };
      }),
    },
  };
}

function questionFrom(value: unknown): Ask | null {
  const held = record(value);
  const call = record(held['tool_call']);
  const prompt = record(held['prompt']);
  const options = Array.isArray(prompt['options']) ? prompt['options'] : [];
  return {
    kind: 'question',
    request: {
      toolId: text(call['tool_call_id']) ?? '',
      header: text(prompt['header']) ?? '',
      question: text(prompt['question']) ?? '',
      multiSelect: prompt['multi_select'] === true,
      options: options.map((option) => {
        const row = record(option);
        return {
          optionId: text(row['option_id']) ?? '',
          label: text(row['label']) ?? '',
          description: line(row['description']),
          preview: line(row['preview']),
        };
      }),
      index: number(held['question_index']) ?? 0,
      total: number(held['total_questions']) ?? 0,
    },
  };
}

/** The thread name a held draft carries, or none when it carries no author. */
function threadFrom(value: unknown): SlackThreadName | null {
  const held = record(value);
  const author = line(held['author']);
  if (author === null) return null;
  return { author, excerpt: line(held['excerpt']) ?? '' };
}

/** The people a held draft tags, dropping rows that name no person at all. */
function taggedFrom(value: unknown): SlackPerson[] {
  if (!Array.isArray(value)) return [];
  return value.flatMap((entry) => {
    const held = record(entry);
    const id = line(held['id']);
    return id === null ? [] : [{ id, name: line(held['name']) }];
  });
}

/** A held post, which the dock names and draws. */
function slackFrom(value: unknown): Ask {
  const held = record(value);
  return {
    kind: 'slack_draft',
    request: {
      id: text(held['id']) ?? '',
      workspace: text(held['workspace']) ?? '',
      conversationLabel: text(held['conversation_label']) ?? '',
      threadTs: text(held['thread_ts']),
      text: text(held['text']) ?? '',
      operation: narrow(held['operation'], SLACK_OPERATIONS, 'unknown'),
      thread: threadFrom(held['thread']),
      tagged: taggedFrom(held['tagged']),
    },
  };
}

/** A browser hand-off: the reason is shown verbatim, the id is what an answer names. */
function browserHandOffFrom(value: unknown): Ask {
  const held = record(value);
  return {
    kind: 'browser_hand_off',
    request: {
      id: text(held['id']) ?? '',
      reason: text(held['reason']) ?? '',
      tab: number(held['tab']) ?? null,
      target: text(held['target']),
    },
  };
}

function terminalHandOffFrom(value: unknown): Ask {
  const held = record(value);
  return {
    kind: 'terminal_hand_off',
    request: {
      id: text(held['id']) ?? '',
      reason: text(held['reason']) ?? '',
      terminal: number(held['terminal']) ?? null,
    },
  };
}

/** A held configuration write: the id is what an answer names, and every
 *  key with both values is what the reader decides on. */
function settingsWriteFrom(value: unknown): Ask {
  const held = record(value);
  const edits = Array.isArray(held['edits']) ? held['edits'] : [];
  return {
    kind: 'settings_write',
    request: {
      id: text(held['id']) ?? '',
      edits: edits.map((edit) => {
        const row = record(edit);
        return {
          key: text(row['key']) ?? '',
          current: row['current'],
          proposed: row['proposed'],
          unset: row['unset'] === true,
          removed: row['removed'] === true,
        };
      }),
    },
  };
}

/** An attachment a held vault call names, or none when it names none. */
function vaultAttachmentFrom(value: unknown): VaultAttachment | null {
  const held = record(value);
  const name = line(held['name']);
  if (name === null) return null;
  return {
    name,
    size: number(held['size']) ?? 0,
    replaces: line(held['replaces']),
  };
}

/** A held vault call: the id is what an answer names, and every field here is
 *  safe to draw by the draft's own contract - no secret value rides it. */
function vaultFrom(value: unknown): Ask {
  const held = record(value);
  return {
    kind: 'vault',
    request: {
      id: text(held['id']) ?? '',
      tool: text(held['tool']) ?? '',
      summary: text(held['summary']) ?? '',
      itemId: line(held['item_id']),
      itemName: line(held['item_name']),
      field: line(held['field']),
      destination: line(held['destination']),
      maskedDiff: line(held['masked_diff']),
      attachment: vaultAttachmentFrom(held['attachment']),
      needsUnlock: held['needs_unlock'] === true,
    },
  };
}

/** One action inside a held vault batch: the same draw facts a single call's
 *  draft carries, and nothing a secret could hide in. */
function vaultBatchItemFrom(value: unknown): VaultBatchItem {
  const held = record(value);
  return {
    tool: text(held['tool']) ?? '',
    summary: text(held['summary']) ?? '',
    itemId: line(held['item_id']),
    itemName: line(held['item_name']),
    field: line(held['field']),
    destination: line(held['destination']),
    maskedDiff: line(held['masked_diff']),
    attachment: vaultAttachmentFrom(held['attachment']),
  };
}

/** A held vault batch: the id is what an answer names, and every field here is
 *  safe to draw by the draft's own contract - no secret value rides it. A
 *  non-array `actions` narrows to an empty list so the card draws an empty list
 *  rather than crashing; the server never sends one because an empty batch is
 *  refused. */
function vaultBatchFrom(value: unknown): Ask {
  const held = record(value);
  const actions = Array.isArray(held['actions']) ? held['actions'] : [];
  return {
    kind: 'vault_batch',
    request: {
      id: text(held['id']) ?? '',
      summary: text(held['summary']) ?? '',
      actions: actions.map(vaultBatchItemFrom),
      needsUnlock: held['needs_unlock'] === true,
    },
  };
}

/** A document hand-off: the id is what an answer names, the path what Open
 *  opens. */
function documentHandOffFrom(value: unknown): Ask {
  const held = record(value);
  return {
    kind: 'document_hand_off',
    request: {
      id: text(held['id']) ?? '',
      path: text(held['path']) ?? '',
      reviewable: held['reviewable'] === true,
      reason: text(held['reason']) ?? '',
    },
  };
}

/**
 * What a call is about, read from the field the CLI fills for the tool it named.
 *
 * The raw input is the fallback rather than nothing: Grep and Glob carry a
 * `pattern`, NotebookEdit a `notebook_path` and Task a prompt, so a list of
 * three keys leaves several tools drawing no subject at all.
 */
function subjectOf(raw: unknown): string {
  const input = record(raw);
  // **The server's own order**, so the client shows the same subject the view
  // this client replaced showed: Claude's one-line description first - it reads
  // better than a command that opens with a long `cd` - then the command, path
  // or url it is about.
  const description = line(input['description']);
  if (description !== null) return description;
  for (const key of ['command', 'file_path', 'url']) {
    const value = text(input[key]);
    if (value !== null) return value;
  }
  return JSON.stringify(input) ?? '';
}

/** One slash command the CLI advertised. */
export interface Advisory {
  name: string;
  description: string;
}

/** One subagent type the CLI catalogue names. */
export interface AgentType {
  name: string;
  description: string;
}

/**
 * The commands the CLI last advertised for this seat.
 *
 * The wire carries the names bare and adds the leading slash here, matching
 * `ViewSurface::slash_commands`: a row draws the name as it is typed.
 */
export function advisoriesFrom(value: unknown): Advisory[] {
  return list(value).map((entry) => {
    const row = record(entry);
    return { name: text(row['name']) ?? '', description: text(row['description']) ?? '' };
  });
}

/** The subagent types the CLI advertised, which the `&` list draws. */
export function agentTypesFrom(value: unknown): AgentType[] {
  return list(value).map((entry) => {
    const row = record(entry);
    return { name: text(row['name']) ?? '', description: text(row['description']) ?? '' };
  });
}

/** One session a seat can resume, as the `/resume` list draws it. */
export interface ResumeSession {
  id: string;
  summary: string;
}

/**
 * The sessions the core says this seat can jump back to, newest first.
 *
 * The order is the core's and is kept: it is recency, which the row itself
 * cannot say, and the list offers it in that order rather than re-sorting.
 */
export function resumeSessionsFrom(value: unknown): ResumeSession[] {
  const rows: ResumeSession[] = [];
  for (const entry of list(value)) {
    const row = record(entry);
    const id = text(row['session_id']);
    if (id === null || id === '') continue;
    rows.push({ id, summary: text(row['summary']) ?? '' });
  }
  return rows;
}

/** One file the seat's index holds, as the `@` list ranks it. */
export interface FileEntry {
  relPath: string;
  relPathLower: string;
  basenameLower: string;
  depth: number;
}

/** The FILE entries of an index: the walk lists its directories too (a
 *  `rel_path` ending in `/`), and a directory is not a row a file list
 *  draws - the tree derives its own. */
export function filesOnly(entries: FileEntry[]): FileEntry[] {
  return entries.filter((entry) => !entry.relPath.endsWith('/'));
}

/** The seat's file index, keyed by path relative to the session's own root. */
export function filesFrom(value: unknown): FileEntry[] {
  const entries = record(record(value)['entries']);
  return Object.values(entries).map((entry) => {
    const row = record(entry);
    const relPath = text(row['rel_path']) ?? '';
    return {
      relPath,
      relPathLower: text(row['rel_path_lower']) ?? relPath.toLowerCase(),
      basenameLower: text(row['basename_lower']) ?? relPath.toLowerCase(),
      depth: number(row['depth']) ?? 0,
    };
  });
}

function list(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}

/**
 * The machine turn in force, from the two facts the state keeps apart.
 *
 * **A handoff outranks a compaction**, which is the wire's own order - and a
 * compaction the handoff ran over is still there when the handoff ends, so it
 * takes the box back rather than leaving it live for one round trip.
 */
export function machineInForce(composer: {
  machine: MachineTurn | null;
  compacting: boolean;
}): MachineTurn | null {
  if (composer.machine === 'handoff') return 'handoff';
  return composer.compacting ? 'compacting' : composer.machine;
}

/** Nothing a composer draws, for a seat whose page is still reading. */
export const NO_COMPOSER: ComposerState = {
  take: null,
  notice: null,
  machine: null,
  compacting: false,
  bind: 'right_cmd',
  mode: 'auto',
};
