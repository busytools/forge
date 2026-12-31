/**
 * One call, as the row it draws.
 *
 * **A call's result arrives in a USER frame**, because that is the shape the
 * wire uses for it. It is not something the reader said, and drawing it as one
 * puts a command's output in a bubble attributed to the person who ran it.
 *
 * **What a call's body is comes from two places**, and both have to be read:
 * a mutation's diff is in the call's own INPUT, because the wire sends it with
 * the call, and everything else is in the result that answers it.
 */

import { lineDiff } from '../format/diff';
import { bashEditDiffOf, headerOf, hunkLines, type BashEditDiff, type HunkLine } from './bash-diff';
import { decisionOf, decisionTitle, decisionWord, type Decision } from './decisions';
import {
  browserVerb,
  isBrowserTool,
  isEdit,
  mcpParts,
  type CallStatus,
  type KindRow,
  rowOf,
} from './families';
import { forgeCardOf, forgeRowTitle, type ForgeCard } from './forge';
import { firstText } from './result-json';
import { firstLine, headline, stripEscapes, toolName } from './text';
import {
  bodyPayload,
  isToolSearch,
  keywordSuffix,
  loadedNames,
  queryOf,
  selectNames,
  selectTitle,
  type LoadedTool,
} from './toolsearch';

/** What a call's row opens on. */
export type CallBody =
  | { kind: 'text'; text: string }
  /** A failed call's own words, the CLI's envelope read off in the fold. */
  | { kind: 'error'; message: string; detail: string }
  | { kind: 'diff'; old: string; new: string }
  | { kind: 'hunk'; header: string; lines: HunkLine[] }
  | { kind: 'image'; mime: string | null; uri: string | null }
  /** The bytes a served page left out of a record the row would have read (#2374). */
  | { kind: 'omitted'; bytes: number }
  /**
   * A tool-search result: the raw query and the tools it loaded (short and
   * wire names), with any other text the result carried under them.
   */
  | { kind: 'tools'; query: string; loaded: LoadedTool[]; note: string | null };

export type { HunkLine };

/** What a mutation's result says about itself, drawn as one line under its diff. */
export interface MutationMarks {
  /** How many hunks the change drew, which is what says there is a line to draw at all. */
  hunks: number;
  /** How many lines it added, and how many it removed: the size of the change. */
  added: number;
  removed: number;
  /** Whether the edit replaced every match rather than the first. */
  all: boolean;
  /** Whether the file changed outside this edit, which the CLI reports on the result. */
  outside: boolean;
  /** The bytes the served page left out of this call's record, or `null` (#2374). */
  omitted: number | null;
}

/**
 * What the wire reports about a call it runs as a TASK, backgrounded or not.
 *
 * The launch result of a backgrounded call says only that the command started,
 * so a fold that settles the call from its result draws a running command as a
 * finished one. The task frames are what say otherwise: `task_started` opens
 * the call's own clock and says whether it outlives its turn, `task_updated`
 * carries the ending, and `task_notification` carries what the harness said.
 */
export interface TaskFact {
  status: CallStatus;
  /**
   * Whether the wire said this task outlives its turn.
   *
   * **The note is only for that case.** A foreground call's own result already
   * carries what it came back with, and a dispatched agent's report is the
   * call's own body - drawing the harness's summary under either one repeats
   * what the row already says, once in the row's title and once in the line.
   */
  backgrounded: boolean;
  /**
   * What the harness said when the task ended, when it said anything.
   *
   * The tone is the status word's reading for the call row's tail: green for
   * a task that finished, amber for one that was stopped, red for one that
   * failed or was killed, and `null` for a word this page does not know,
   * which is not a failure and is not a success. **The ending row's glyph
   * reads the same word through the notice severity instead** - the info
   * circle for a clean or unknown status - so green and no-tone never reach
   * it.
   */
  note: { text: string; tone: 'sum' | 'warn' | 'fail' | null } | null;
}

/** One call, as its own row. */
export interface ToolLeaf {
  /** The `tool_use` id the wire gave it, which is what its result names. */
  id: string;
  /** The class this call belongs to, which a row picks its glyph from. */
  row: KindRow;
  /** The CLI's own name for the tool. */
  name: string;
  /** What the row draws as the call's name. */
  title: string;
  /**
   * The command the call ran, when it ran one.
   *
   * Separate from the title because a call given a description is named by
   * that instead, and the command it actually ran would then appear nowhere:
   * the body leads with it, so the whole of it stays readable even where the
   * row's own title is capped.
   */
  command: string | null;
  status: CallStatus;
  /**
   * Whether the CLI ran this call as a background task.
   *
   * Read by the row to ask for the command's own output when it opens: the
   * file the CLI streamed it to is named only by the task's own frames, so a
   * call that ran in the foreground has none to ask about.
   */
  backgrounded: boolean;
  /**
   * What the harness said when a BACKGROUNDED call ended: drawn as the last
   * line of the box the call's result drew, and `null` for every other call.
   */
  note: { text: string; tone: 'sum' | 'warn' | 'fail' | null } | null;
  /**
   * The task a `TaskStop` ended on this call, or null for every call no stop
   * touched.
   *
   * **The tool path sends no ending of its own** - no `task_updated`, no
   * `task_notification`, and no registry change (4b35ed0e) - so the tool's
   * own answer is the only thing that settles the call, and the row states
   * it by this task id.
   */
  stop: string | null;
  /** What the row opens on. Empty for a call that has not come back yet. */
  body: CallBody[];
  /**
   * What the result said about a mutation, or `null` for every other call.
   *
   * Drawn as one line under the diff, and only where a mark is true: a reader
   * acts on "every match" and on "changed outside this edit", and the default
   * of both is nothing to say.
   */
  mutation: MutationMarks | null;
  /**
   * The edit diff a foreground Bash call's result carried, or `null` for every
   * other call and for a record that carries none.
   *
   * The record is opaque JSON read through the pure parser, so a malformed
   * shape answers `null` and the call's output still draws.
   */
  bashDiff?: BashEditDiff | null;
  /**
   * The System One decision the result carried, or `null` for every other
   * call and for a result the page could not read - which draws as the raw
   * text it is, never dropped.
   */
  decision: Decision | null;
  /**
   * The `forge` family card the result carried, or `null` for every other
   * call and for a result the page could not read - which draws as the raw
   * text it is, never dropped.
   */
  forge: ForgeCard | null;
  /**
   * The skill's own markdown, for a `Skill` call, or null for every other
   * call.
   *
   * The CLI injects a skill's body as a user frame after the call that loaded
   * it, and the fold attaches it here so the row that names the skill is the
   * row that opens onto it - the launch result ("Launching skill: ...") is the
   * CLI talking to itself, and the body is what the skill is.
   */
  skill: string | null;
  /**
   * The image a call's result carried, or null for every other call.
   *
   * A `Read` of a screenshot comes back as an image block in its result, and
   * the row that read it is where a reader looks for it. Held as the wire's
   * own base64 so the page can draw it from a data URL, and drawn only when
   * the row is open - the decode is real, and a column of closed rows must
   * not pay it.
   */
  image: { mime: string; data: string } | null;
  /**
   * The harness's own line about that image ("original WxH, displayed at ..."),
   * which arrives as a user frame right after the result. The fold attaches
   * it here so it draws as the picture's caption rather than as a turn of the
   * reader's own.
   */
  imageNote: string | null;
  /**
   * The permission refusal the CLI reported for this call, absent for a call
   * it let run.
   *
   * A refusal arrives as a `system/permission_denied` frame with no result of
   * its own, and the call it names is where it draws: the frame's subtype is
   * the row's chip and its reason the row's words, rather than a notice under
   * the call repeating what the call already says (#2764).
   */
  denied?: Denial;
  /**
   * The provider continuation state an assistant message carried immediately
   * before this call, absent for every call nothing preceded.
   *
   * OpenRouter rides its deferred-tools state in a `redacted_thinking` block,
   * which arrives as its own assistant message right before the `tool_use` it
   * continues. The fold anchors the block here so it draws as a chip on the
   * call it belongs to instead of a row of its own, with the block itself
   * behind the row's raw control (rule 25).
   */
  providerState?: ProviderState;
}

/** A provider continuation block, anchored to the call it continues. */
export interface ProviderState {
  /** What the block is, as the row's body says it. */
  text: string;
  /** The block exactly as it arrived, for the raw control. */
  raw: string;
}

/** The permission refusal a call's own row carries. */
export interface Denial {
  /** The wire's type for the refusal, which is what the row's chip says. */
  mark: string;
  /** Why the CLI refused it, or `null` where the frame gave no reason. */
  reason: string | null;
}

/**
 * Whether a call's body is drawn without being asked for: a decision's block,
 * a mutation's diff, or a Bash call's whole drawn body (command output rows
 * plus the diff's rows) while it is small enough to draw.
 *
 * **A very large diff is not drawn open.** Laying one out costs WebKit a full
 * pass over it on every dirty, which pins the renderer on the seat holding it
 * - a real diff of ~245,000px froze the page that drew it, its loading line
 * included. A row over the bound starts closed; one click still opens it, and
 * nothing is dropped. A Bash row's whole drawn body is bounded because the
 * server caps only `tool_use_result`, not the visible output text.
 */
export function opensByDefault(
  name: string,
  body: CallBody[],
  decision: Decision | null,
  bashDiff: BashEditDiff | null = null,
): boolean {
  // A decision opens for the same reason a small edit does: the answer is the
  // point of the call, and a closed row would say only that something was
  // asked. The distribution's own bound keeps it safe - a choice tops out at
  // 255 options, far under the diff bound above.
  // A capped record opens for the same reason: the omission is the body, and
  // a closed row would hide the one fact the row exists to say (#2374).
  // A Bash call that changed files through the shell opens like the mutation
  // it is - the diff is the point of the row - under the same bound over its
  // whole drawn body. The server caps only `tool_use_result`, not the visible
  // output text, so command output rows and the diff's rows are counted
  // together and a huge row starts closed like a huge Edit.
  return (
    decision !== null ||
    body.some((piece) => piece.kind === 'omitted') ||
    (isEdit(name) && drawnDiffLines(body) <= OPEN_DIFF_LINES) ||
    (name === 'Bash' && bashDiff !== null && drawnBashBodyLines(body, bashDiff) <= OPEN_DIFF_LINES)
  );
}

/**
 * The most rows a mutation's diff, or a Bash call's open body with an edit
 * diff, draws without being asked.
 */
const OPEN_DIFF_LINES = 2000;

/**
 * The rows a body's diff pieces would draw, counted as the ROW draws them.
 *
 * **Rows, not newlines.** The drawing wraps, so a file of a few enormous lines
 * draws hundreds of thousands of pixels: one real diff carried a 441,094
 * character line, which a newline count reads as one. Counting the wrapped
 * rows is the unit the layout cost is actually in.
 */
function drawnDiffLines(body: CallBody[]): number {
  let lines = 0;
  for (const piece of body) {
    if (piece.kind === 'diff') {
      // The two sides draw as a line diff, so the context rows count too, and
      // the grid draws one row per blank line like a hunk.
      for (const line of lineDiff(piece.old, piece.new)) {
        lines += Math.max(1, wrappedRows(line.text));
      }
    } else if (piece.kind === 'hunk') {
      // The grid draws one row per hunk line, blank text included.
      for (const line of piece.lines) lines += Math.max(1, wrappedRows(line.text));
    }
  }
  return lines;
}

/**
 * The rows a Bash call's edit diff would draw, counted as the patch panel
 * draws them: every hunk line of every listed file, wrapped at the diff's own
 * column. The headers are chrome rather than rows of the change, the same way
 * a mutation's hunk count leaves them out of `drawnDiffLines`. A skipped diff
 * draws only its caption line and no files or hunks, so it counts no rows.
 */
function drawnBashDiffLines(diff: BashEditDiff): number {
  if (diff.skipped) return 0;
  let lines = 0;
  for (const file of diff.files) {
    for (const hunk of file.hunks) {
      // The grid draws one row per hunk line, blank text included.
      for (const line of hunk.lines) lines += Math.max(1, wrappedRows(line.text));
    }
  }
  return lines;
}

/**
 * The rows a Bash call's open body draws: its output pieces (text, and a
 * failure's message and detail) plus the edit diff's own rows.
 *
 * **The whole body is bounded, not only the diff.** The server caps
 * `tool_use_result`, not the visible output text, so a small diff can ride
 * beside an enormous output; counting both keeps the row under the same bound
 * as an edit.
 */
function drawnBashBodyLines(body: CallBody[], diff: BashEditDiff): number {
  let lines = 0;
  for (const piece of body) {
    if (piece.kind === 'text') {
      lines += wrappedRows(piece.text);
    } else if (piece.kind === 'error') {
      lines += wrappedRows(piece.message) + wrappedRows(piece.detail);
    }
  }
  return lines + drawnBashDiffLines(diff);
}

/** The rows a block of text draws once wrapped, at the diff's own text column. */
function wrappedRows(text: string): number {
  if (text === '') return 0;
  let rows = 0;
  for (const line of text.split('\n')) {
    rows += Math.max(1, Math.ceil(line.length / DIFF_COLUMNS));
  }
  return rows;
}

/** Roughly the diff's text column at a wide window; the bound only needs its order. */
const DIFF_COLUMNS = 76;

/** A field of a JSON object, when it is a string. */
function field(value: unknown, key: string): string | null {
  const held = (value as Record<string, unknown> | null)?.[key];
  return typeof held === 'string' ? held : null;
}

/** A block, as one of the shapes the wire uses. */
export interface Block {
  type?: unknown;
  text?: unknown;
  id?: unknown;
  name?: unknown;
  input?: unknown;
  tool_use_id?: unknown;
  content?: unknown;
  is_error?: unknown;
  media_type?: unknown;
  url?: unknown;
  source?: unknown;
  /** The size forge measured for an attachment whose payload it did not send. */
  forge_bytes?: unknown;
  prompt?: unknown;
  commandMode?: unknown;
  /** The prompt's own id, on a `queued_command` block: the sender's minted one. */
  source_uuid?: unknown;
  thinking?: unknown;
  /** The opaque payload of a `redacted_thinking` block. */
  data?: unknown;
}

/** The blocks of a frame's content, for a frame that carries any. */
export function blocksOf(content: unknown): Block[] {
  return Array.isArray(content) ? (content as Block[]) : [];
}

/**
 * The CLI's own envelope off a FAILED tool result, read in the fold.
 *
 * **The tag is addressed to the model, not to a reader**: it is how a failed
 * tool's message crosses the wire, and drawn raw it is a wall under the diff.
 * Read off only where the call failed - the gate the view this client replaced
 * used (Failed | Killed): a completed result that merely quotes the tags (a
 * Read of the source that emits them) draws verbatim, and unwrapping it would
 * rewrite what the tool actually said. The extraction matches the one in the
 * view this client replaced - the tag search is ASCII-lowercased the way its
 * own scanner was, because JS `toLowerCase()` is length-changing on
 * some non-ASCII letters and the index arithmetic would then slice the
 * original at shifted offsets (`trim()`'s whitespace sets diverge on U+0085
 * and U+FEFF, which no real payload carries). The first line is the message;
 * the rest is the detail under it.
 */
function toolUseError(text: string): { message: string; detail: string } | null {
  const lower = text.replace(/[A-Z]/g, (ch) => ch.toLowerCase());
  const open = '<tool_use_error>';
  const start = lower.indexOf(open);
  if (start === -1) return null;
  const end = lower.indexOf('</tool_use_error>', start + open.length);
  if (end === -1) return null;
  // The envelope's own words are read as PLAIN text, unlike the body around
  // them: a failure draws in the caption lane (`errhint`, the row's tail)
  // where there is no terminal box to render a sequence, so an escape left on
  // them is residue on the page.
  const inner = stripEscapes(text.slice(start + open.length, end)).trim();
  if (inner === '') return null;
  const at = inner.indexOf('\n');
  return at === -1
    ? { message: inner, detail: '' }
    : { message: inner.slice(0, at).trim(), detail: inner.slice(at + 1).trim() };
}

/** A result's content as plain text: the string it answered with, or its text blocks. */
function plainText(content: unknown): string {
  if (typeof content === 'string') return content;
  return blocksOf(content)
    .map((block) => (typeof block.text === 'string' ? block.text : ''))
    .join('\n');
}

/**
 * The task a backgrounded launch opened, when its result names one.
 *
 * **The tool path's only link.** Measured in session 4b35ed0e on CLI 2.1.280:
 * the model called `TaskStop`, the tool answered "Successfully stopped task",
 * and the whole transcript carried no `task_started`, `task_updated` or
 * `task_notification` for that task and no registry change - the background
 * registry kept listing it. So the sentence the launch result carries is what
 * joins the task to its call, and the tool's answer is the only ending.
 */
export function launchedTask(content: unknown): string | null {
  const found = /Command running in background with ID: ([A-Za-z0-9_-]+)/.exec(plainText(content));
  return found?.[1] ?? null;
}

/**
 * Whether a `TaskStop` result reports the stop it was asked for.
 *
 * The tool answers "Successfully stopped task: <id> (<command>)", as a JSON
 * record on both carriers; anything else - an `is_error` refusal or a clean
 * answer about a task already finished - settles nothing.
 */
export function stopSucceeded(result: Block | undefined): boolean {
  if (result === undefined || result.is_error === true) return false;
  return plainText(result.content).includes('Successfully stopped task');
}

/**
 * What a call's result recorded, from the shapes a tool result arrives in.
 *
 * The content is a string for most tools and a block array for a few, and both
 * are read here: a result drawn as nothing is a row that expands to an empty
 * box. `failed` is the call's own settle: only there is the CLI's error
 * envelope read off (see `toolUseError`), and a completed result draws
 * verbatim, tags and all.
 *
 * **Escapes stay on the text.** The terminal box that draws a command's output
 * reads them into the page's own colours (`Ansi.svelte`), so stripping them
 * here would throw the colour away before the one renderer that can use it
 * ever saw it. Every other consumer of a body - a failure's reason, a card's
 * prose, a source file - strips at its own draw, where plain text is what it
 * wants.
 */
export function bodyOf(content: unknown, failed = false): CallBody[] {
  if (typeof content === 'string') {
    // Emptiness is read off the STRIPPED text: a result that is only escape
    // sequences is a result that said nothing, and drawing it would leave a
    // row that expands to an empty box.
    if (stripEscapes(content).trim() === '') return [];
    const said = failed ? toolUseError(content) : null;
    return [said === null ? { kind: 'text', text: content } : { kind: 'error', ...said }];
  }
  const out: CallBody[] = [];
  for (const block of blocksOf(content)) {
    if (block.type === 'text' && typeof block.text === 'string') {
      if (stripEscapes(block.text).trim() !== '') {
        const said = failed ? toolUseError(block.text) : null;
        out.push(said === null ? { kind: 'text', text: block.text } : { kind: 'error', ...said });
      }
    }
    if (block.type === 'image') {
      // The wire nests both under `source`, which is the shape a user turn's
      // own attachment carries: read off the block they are always absent, and
      // a tool's image draws with no mime at all.
      out.push({
        kind: 'image',
        mime: field(block.source, 'media_type'),
        uri: field(block.source, 'url'),
      });
    }
  }
  return out;
}

/**
 * The diff a mutation carries in its own input, which is where the wire puts
 * it.
 *
 * **The four mutations do not share one input shape, and each writes its
 * sides differently.** `Write` carries the whole FILE rather than a change to
 * it, so its content is the ADDED side and nothing was removed: read the
 * other way round it draws a file the session just wrote as a file it
 * deleted, in a card that opens without being clicked. `MultiEdit` carries a
 * list of edits, one hunk each. `NotebookEdit` carries a cell's new source
 * and no old side at all.
 *
 * A mutation whose input this page cannot read draws no diff rather than an
 * empty card, which is what an unread shape would otherwise leave open on
 * screen.
 */
function diffsOf(name: string, input: unknown): CallBody[] {
  if (!isEdit(name)) return [];
  const path = field(input, 'file_path') ?? field(input, 'notebook_path');
  if (path === null) return [];

  if (name === 'Write') return created(field(input, 'content') ?? '');
  if (name === 'NotebookEdit') return created(field(input, 'new_source') ?? '');
  if (name === 'MultiEdit') {
    const edits = (input as { edits?: unknown } | null)?.edits;
    if (!Array.isArray(edits)) return [];
    return edits.flatMap((edit) =>
      hunk(field(edit, 'old_string') ?? '', field(edit, 'new_string') ?? ''),
    );
  }
  return hunk(field(input, 'old_string') ?? '', field(input, 'new_string') ?? '');
}

/**
 * The CLI's own hunks for a mutation, which is where the change's position and
 * its context are.
 *
 * **The result carries them and this page used to ignore them**: one
 * `structuredPatch` entry per hunk, each with the range it covers before and
 * after and the lines themselves, a space for context, `-` for removed and `+`
 * for added. Without them a diff is two sides with nothing saying where in the
 * file they sit - which is what the row drew until now.
 *
 * A result that carries no patch (a tool the CLI does not describe this way, a
 * transcript row written before it did) leaves the input's own two sides to
 * draw, which is what `diffsOf` is for.
 */
function hunksOf(record: unknown): CallBody[] {
  const patch = (record as { structuredPatch?: unknown } | null)?.structuredPatch;
  if (!Array.isArray(patch)) return [];
  const out: CallBody[] = [];
  for (const entry of patch) {
    const hunk = entry as {
      oldStart?: unknown;
      oldLines?: unknown;
      newStart?: unknown;
      newLines?: unknown;
      lines?: unknown;
    };
    const lines = hunkLines(hunk.lines, Number(hunk.oldStart ?? 1), Number(hunk.newStart ?? 1));
    if (lines.length === 0) continue;
    out.push({ kind: 'hunk', header: headerOf(hunk), lines });
  }
  return out;
}

/**
 * How many bytes a frame's structured record carried, when the served page
 * omitted it (#2374): the server caps `tool_use_result` and leaves
 * `{ omitted, bytes }` in its place, so a call that read the record says so
 * rather than drawing blank.
 */
export function omittedRecord(record: unknown): number | null {
  const held = record as { omitted?: unknown; bytes?: unknown } | null;
  return held?.omitted === true && typeof held.bytes === 'number' ? held.bytes : null;
}

/** `omitted, N bytes`, in the units a reader thinks in. */
export function omittedText(bytes: number): string {
  if (bytes >= 1_048_576) return `omitted, ${(bytes / 1_048_576).toFixed(1)} MB`;
  if (bytes >= 1_024) return `omitted, ${Math.round(bytes / 1_024)} KB`;
  return `omitted, ${bytes} bytes`;
}

/**
 * What a mutation's body draws: the CLI's hunks where the result carries them,
 * and the call's own two sides where it does not.
 *
 * **An omitted record leaves an edit's body to the call's input and names its
 * size on the marks line** (#2374): the row draws what it can still read - the
 * edit's own two sides - and `MutationMarks.omitted` carries the bytes the
 * served page left out, so the marker reads as one more figure beside
 * `1 hunk · +1 -1` rather than as a body of its own. A capped question has no
 * patch to draw, so its body carries the omission alone and the row opens on
 * it.
 */
function mutationBody(name: string, input: unknown, record: unknown): CallBody[] {
  if (!isEdit(name)) {
    const omitted = omittedRecord(record);
    if (omitted === null || name.toLowerCase() !== 'askuserquestion') return [];
    return [{ kind: 'omitted', bytes: omitted }];
  }
  const hunks = hunksOf(record);
  return hunks.length > 0 ? hunks : diffsOf(name, input);
}

/**
 * What a mutation's row says under its diff, or `null` for a call that is not a
 * mutation.
 *
 * **Counted from what the row actually drew**, so the figures cannot disagree
 * with the change above them: the hunks the result carried, or the two sides
 * the fallback drew as one.
 */
function marksOf(
  name: string,
  input: unknown,
  body: CallBody[],
  record: unknown,
): MutationMarks | null {
  if (!isEdit(name)) return null;
  let hunks = 0;
  let added = 0;
  let removed = 0;
  for (const part of body) {
    if (part.kind === 'hunk') {
      hunks += 1;
      for (const line of part.lines) {
        if (line.kind === 'add') added += 1;
        else if (line.kind === 'del') removed += 1;
      }
    } else if (part.kind === 'diff') {
      hunks += 1;
      // Count the rows the drawing marks, not the raw sides: a two-sided
      // change keeps its shared lines as context and only the differing
      // lines are removals and additions.
      for (const line of lineDiff(part.old, part.new)) {
        if (line.kind === 'add') added += 1;
        else if (line.kind === 'del') removed += 1;
      }
    }
  }
  const all = (input as { replace_all?: unknown } | null)?.replace_all === true;
  const outside = (record as { userModified?: unknown } | null)?.userModified === true;
  return { hunks, added, removed, all, outside, omitted: omittedRecord(record) };
}

/**
 * A file the call created, as git and GitHub draw one.
 *
 * **The range is knowable even though the wire sends no patch for it**: a
 * create goes from line zero to however many lines it wrote, which is the one
 * first hunk `@@ -0,0 +1,N @@`, and every line of it is an addition. The
 * alternative is what the row drew before - the whole file as a bare run of
 * plus lines with nothing saying what it was or where it started.
 */
function created(content: string): CallBody[] {
  if (content.trim() === '') return [];
  const lines = content.split('\n');
  // A trailing newline ends the last line rather than starting an empty one.
  if (lines[lines.length - 1] === '') lines.pop();
  return [
    {
      kind: 'hunk',
      header: `@@ -0,0 +1,${lines.length} @@`,
      lines: lines.map((text, at) => ({ kind: 'add' as const, text, old: null, new: at + 1 })),
    },
  ];
}

/**
 * One hunk, or none when it says nothing: an empty old side and an empty new
 * one is no change.
 *
 * **The path is checked above and not carried here.** The row's own title is
 * the file, whole, so a hunk naming it again drew the same path twice on one
 * row; what is left of the check is that a mutation with no path in its input
 * draws nothing at all.
 */
function hunk(old: string, added: string): CallBody[] {
  if (old.trim() === '' && added.trim() === '') return [];
  return [{ kind: 'diff', old, new: added }];
}

/** The line an asked question titles its row by, or null when it asked none. */
function questionTitle(input: unknown): string | null {
  const questions = (input as { questions?: unknown } | null)?.questions;
  const first = Array.isArray(questions)
    ? (questions[0] as { question?: unknown } | undefined)
    : undefined;
  const asked = first?.question;
  if (typeof asked !== 'string') return null;
  const line = firstLine(asked);
  return line === '' ? null : line;
}

/**
 * What names a call on its row: its input where that says something, its tool otherwise.
 *
 * **The path as the wire gave it rather than cut against the working tree.** A
 * mutation's row draws the same file twice - its title, and the header of the
 * diff under it - so shortening one of them is the row disagreeing with itself
 * about which file it is. The view this client replaced put the whole of it on
 * the row (`Edit /Users/.../home.css`), which is the reference this follows.
 */
function titleOf(
  name: string,
  input: unknown,
  record: unknown,
  searchLoaded: string[] | null = null,
): string {
  // A decision's row IS the question it asked: the tool word reads as plumbing
  // a reader scans past, and the question is the one thing they scan for
  // (the maintainer, 2026-10-12). A call that named nothing keeps the word, which is the
  // same fallback every other family's row has.
  const word = decisionWord(name);
  if (word !== null) return decisionTitle(input) ?? word;
  // A stop's row names the task it stopped: the tool's own name alone would
  // leave a reader without the one id the row is about.
  if (name === 'TaskStop') {
    const task = field(input, 'task_id');
    return task === null ? name : `${name} ${task}`;
  }
  // **A CAPPED question that reaches a leaf is titled by the question it
  // asked** (#2374): the fold draws a capped question as its card, and this is
  // the fallback for a leaf built without one (a dispatch timeline's row), so
  // the row still says the question rather than the tool's name.
  if (name.toLowerCase() === 'askuserquestion' && omittedRecord(record) !== null) {
    const asked = questionTitle(input);
    if (asked !== null) return asked;
  }
  const said = headline(name, input);
  const named = said === name ? toolName(name) : said;

  if (isToolSearch(name)) {
    const query = queryOf(input);
    if (query === '' || searchLoaded === null) return named;
    const asked = selectNames(query);
    return asked === null
      ? `${named}${keywordSuffix(searchLoaded.length)}`
      : selectTitle(asked, searchLoaded);
  }
  // **A browser call says `browser`, not the driver's server name.** These
  // used to come over the wire under `playwright`, which is plumbing: the
  // browser is the server's. The URL a navigate carries is its own headline;
  // a call with nothing on it falls back to the verb, so a snapshot reads
  // `browser: snapshot` rather than repeating the tool's raw name.
  if (isBrowserTool(name)) {
    const verb = browserVerb(name);
    return `browser: ${said === name ? verb : said}`;
  }
  // **A server's row says which server**: the lane whose label carried it is
  // gone, and `list` from two servers is one word for two things. Forge's own
  // tools are bare names now, and a legacy `mcp__forge__` name on replay is
  // still forge's own call: neither wears a server prefix.
  const mcp = mcpParts(name);
  return mcp === null || mcp.server === 'forge' ? named : `${mcp.server}: ${named}`;
}

/**
 * One call, from the wire's own fields.
 *
 * `result` is what a later frame recorded for it, when one has arrived: a call
 * that has not come back yet still carries what its own input says, because an
 * edit's diff is in the call rather than in the answer.
 *
 * `task` settles the call when the wire gave it an ending, and holds it open
 * only where the wire said the task OUTLIVES its turn: such a call's launch
 * result says only that the command started, so it has to draw as running
 * however clean that result was. A foreground task still running is settled by
 * its result and the turn's verdict, like a call with no task frame at all -
 * so an abandoned foreground call draws failed rather than running.
 *
 * `abandoned` is the turn's verdict on a call it never answered: a turn that
 * failed is a turn whose open calls never get a result, and they draw as
 * failed rather than as still running - which is what the view this client
 * replaced did with them on the same frame.
 *
 * `stop` is the task a successful `TaskStop` ended on this call: the tool path
 * sends no task frame, so the call that would otherwise settle at its launch
 * result settles as the kill the tool reported.
 *
 * `vaultAskPending` is the seat's pending vault ask: a held vault call draws
 * its waiting chip while one is pending and the running chip once none is.
 */
export function leafOf(
  id: string,
  name: string,
  input: unknown,
  result: Block | undefined,
  record: unknown = undefined,
  task: TaskFact | undefined = undefined,
  abandoned = false,
  stop: string | null = null,
  denied: Denial | null = null,
  vaultAskPending = true,
): ToolLeaf {
  const body = mutationBody(name, input, record);
  const search = isToolSearch(name);
  // A backgrounded call is held open by its TASK fact and nothing else: the
  // view this client replaced cleared its background roster before a resume's
  // sweep, so a task with no live frames behind it fails like every other open
  // call, and an input-keyed exemption would leave exactly the #1836 spinner
  // standing for a backgrounded call killed mid-launch.
  const settled =
    stop !== null
      ? 'killed'
      : task !== undefined && (task.backgrounded || task.status !== 'in_progress')
        ? task.status
        : settledBy(result, abandoned);
  // The loaded title and match suffix belong to a clean settled call: pending,
  // in_progress, failed, denied, killed and backgrounded rows name the query,
  // not a load - a backgrounded call settles on its launch ack.
  const searchLoaded =
    search &&
    settled === 'completed' &&
    result !== undefined &&
    result.is_error !== true &&
    denied === null &&
    task?.backgrounded !== true
      ? loadedNames(result.content, record)
      : null;
  // **A settled call with no result draws no card**: its input describes work
  // that never answered, so a pending card would put "waiting for your
  // approval" on a dead row and hide the failure tail. A result that IS there
  // still builds its card, including a partial-failure vault batch whose
  // `is_error` result carries the per-item results.
  const forge =
    result === undefined && settled !== 'pending' && settled !== 'in_progress'
      ? null
      : forgeCardOf(name, input, result, vaultAskPending);
  // **What the RESULT said**, which is not the same as a body with lines in
  // it: a mutation's body is its diff, drawn from the call's own input, so a
  // refused Edit opens onto a diff whether or not the CLI said a word.
  const answered =
    result === undefined
      ? []
      : search && result.is_error !== true
        ? toolSearchAnswered(queryOf(input), result.content, record)
        : bodyOf(result.content, settled === 'failed' || settled === 'killed');
  const drawn = drawnBody(name, body, result, answered);
  // **A Bash call reads its record for its edit diff and its cap omission.**
  // The diff draws after the output and is the body when the command printed
  // nothing; an omitted record's marker likewise lands after any output.
  const bashDiff = name === 'Bash' ? bashEditDiffOf(record) : null;
  const bashOmitted = name === 'Bash' ? omittedRecord(record) : null;
  const complete =
    bashOmitted === null ? drawn : [...drawn, { kind: 'omitted' as const, bytes: bashOmitted }];
  // A settled call with nothing to open onto says so in words, whichever way
  // it settled: the summary carries no text mark of its own, so the tone alone
  // would be the state's only carrier, and the chevron would open an empty
  // body (#1836, rule 22). A clean answer that drew no line leaves one just as
  // surely as a failure does, and a call still out is the one state that has
  // an empty body and no words, because its body is not written yet.
  // A refusal whose result drew nothing (no result, or no pieces) puts its
  // reason in the body; a tool search whose result is not an error still
  // yields no text or error piece, so its reason draws under its loaded
  // tools; every other call keeps what the result drew when it drew
  // anything.
  const refusal = denied === null ? null : denied.reason;
  const spoken = complete.some((piece) => piece.kind === 'text' || piece.kind === 'error');
  const shown =
    refusal !== null && (answered.length === 0 || (search && !spoken))
      ? [...complete, { kind: 'text' as const, text: refusal }]
      : complete.length === 0 &&
          bashDiff === null &&
          settled !== 'pending' &&
          settled !== 'in_progress'
        ? [{ kind: 'text' as const, text: 'no result' }]
        : complete;
  return {
    id,
    row: rowOf(name),
    name,
    // A card's own title wins: it names the subject the call acted on, which
    // is the one thing on the row a reader scans for - the tool's name reads
    // as plumbing. A failed forge call has no card - its result is the reason,
    // and the reason draws as every failure does - except a partial-failure
    // vault batch, whose results card draws with its chips and title - so its
    // subject comes from the input, and never from the tool it was.
    title:
      forge?.title ??
      forgeRowTitle(
        name,
        input,
        settled === 'failed' || settled === 'killed'
          ? 'failed'
          : settled === 'pending' || settled === 'in_progress'
            ? 'pending'
            : 'settled',
        vaultAskPending,
        result === undefined ? null : firstText(result.content),
      ) ??
      titleOf(name, input, record, searchLoaded),
    command: field(input, 'command')?.trim() || null,
    status: settled,
    backgrounded: task?.backgrounded === true,
    note: task?.backgrounded === true ? task.note : null,
    stop,
    body: shown,
    bashDiff,
    mutation: marksOf(name, input, body, record),
    decision: decisionOf(name, input, result),
    forge,
    skill: null,
    image: imageOf(result),
    imageNote: null,
    ...(denied === null ? {} : { denied }),
  };
}

/** The image a result carried, as the wire's own mime and base64, or null. */
function imageOf(result: Block | undefined): { mime: string; data: string } | null {
  const inner = result?.content;
  if (!Array.isArray(inner)) return null;
  for (const held of inner) {
    const block = held as { type?: unknown; source?: unknown } | null;
    if (block?.type !== 'image') continue;
    const source = block.source as { media_type?: unknown; data?: unknown } | null;
    if (typeof source?.data !== 'string' || source.data === '') continue;
    return {
      mime: typeof source.media_type === 'string' ? source.media_type : 'image/png',
      data: source.data,
    };
  }
  return null;
}

/**
 * What a call's body draws, which for a mutation is its diff and nothing else.
 *
 * The result's own text repeats the diff's path and carries the CLI's note on
 * the file state, which is an instruction to the model rather than anything a
 * reader acts on; the view this client replaced drew the diff and returned
 * there for both `Edit` and `Write`. A failed mutation is the other way round:
 * its text is the reason nothing changed - "String to replace not found in
 * file", "File has not been read yet" - and that view kept it (its guard was
 * `if !is_error`), so a row that dropped it would say the edit failed and
 * never say why. Where there is no diff the text is all there is, and either
 * way the call still settles on its result.
 */
function drawnBody(
  name: string,
  body: CallBody[],
  result: Block | undefined,
  answered: CallBody[],
): CallBody[] {
  if (result === undefined) return body;
  if (result.is_error !== true && isEdit(name) && body.some((part) => part.kind !== 'text')) {
    return body;
  }
  return [...body, ...answered];
}

/**
 * A tool-search call's open body: the query, the loaded tools and any other
 * text the result carried, with any image blocks the generic body draws.
 */
function toolSearchAnswered(query: string, content: unknown, record: unknown): CallBody[] {
  const pieces: CallBody[] = [{ kind: 'tools', ...bodyPayload(query, content, record) }];
  for (const piece of bodyOf(content, false)) {
    if (piece.kind === 'image') pieces.push(piece);
  }
  return pieces;
}

/** What settles a call with no task frame of its own: its result, or the turn that never sent one. */
function settledBy(result: Block | undefined, abandoned: boolean): CallStatus {
  if (result === undefined) return abandoned ? 'failed' : 'pending';
  return result.is_error === true ? 'failed' : 'completed';
}
