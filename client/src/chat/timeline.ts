/**
 * A dispatch's own frames, read into the timeline its row draws.
 *
 * **The card says how the instance is doing; the frames say what it did.**
 * The record's card carries the liveness, the usage and the last four calls;
 * the turn's own messages carry every call in order, each with its input, its
 * result and its clock. They are already in hand: a dispatched agent's frames
 * ride the turn they ran in, under the parent id that names the dispatch.
 *
 * **Each call is built as the session's own tool leaf.** The row draws them
 * through the same component the session draws its calls with - same glyph,
 * same title, same body - because a second rendering of the same facts is a
 * second thing to keep in step.
 *
 * Read lazily, only for a row that is open: a shut row pays nothing.
 */

import { taskStatus } from './families';
import {
  blocksOf,
  leafOf,
  type Block,
  type Denial,
  type ProviderState,
  type TaskFact,
  type ToolLeaf,
} from './leaves';
import {
  carriedValue,
  hookBatchOf,
  providerStateMarker,
  providerStateOf,
  taskLine,
  type HookBatchLeaf,
  type Notice,
} from './units';

/** One line of the instance's own work. */
type SubLine =
  | { kind: 'call'; leaf: ToolLeaf }
  | { kind: 'prose'; text: string }
  | { kind: 'thought'; text: string }
  /** One of the instance's own stop-hook batches, drawn with the batch's
   * hooks behind it: its steps and its hooks in the same expansion. */
  | { kind: 'hook'; batch: HookBatchLeaf }
  /** A notice with no call on the page to attach it to: it draws with the
   * session notice's level glyph and the wire's own subtype as its chip. */
  | { kind: 'notice'; text: string; mark: string }
  /** A provider continuation block with no call to anchor to: the session's
   * own marker row (payload behind the open), never the refusal line. */
  | { kind: 'marker'; notice: Notice };

/** Everything the row's expansion reads off a dispatch's frames. */
interface DispatchFrames {
  /** The brief the dispatch carried, which is the prompt it was given. */
  brief: string | null;
  /** The model the dispatch named, when it named one. */
  model: string | null;
  /** The isolation the dispatch asked for (a worktree), when it asked. */
  isolation: string | null;
  /** The CLI's own handle for the task, off the roster's first frame. */
  taskId: string | null;
  /** How deep the task nested, off the roster. */
  depth: number | null;
  /** The CLI's word for what kind of task it is (`local_agent`, `local_bash`). */
  taskType: string | null;
  /** Where the CLI writes the instance's own transcript, off its ending. */
  outputFile: string | null;
  /** The lines: the instance's calls (as the session's own tool rows) and the
   * prose between them, in order. */
  lines: SubLine[];
  /** The calls the CLI's heartbeat has beaten for, by call id. */
  beats: Set<string>;
}

/** The frame shapes this reader touches, as loosely as the wire is held. */
interface Frame {
  type?: unknown;
  subtype?: unknown;
  parent_tool_use_id?: unknown;
  tool_use_id?: unknown;
  /** `system/permission_denied`'s refused tool. Its words ride `message`,
   * which every other shape nests an envelope in, so they are read off the
   * raw record below. */
  tool_name?: unknown;
  /** A reason token a refusal may carry beside its message. */
  decision_reason?: unknown;
  task_id?: unknown;
  spawn_depth?: unknown;
  task_type?: unknown;
  output_file?: unknown;
  is_backgrounded?: unknown;
  status?: unknown;
  summary?: unknown;
  hookCount?: unknown;
  patch?: unknown;
  tool_use_result?: unknown;
  message?: { content?: unknown };
}

function obj(value: unknown): Record<string, unknown> {
  return typeof value === 'object' && value !== null ? (value as Record<string, unknown>) : {};
}

function str(value: unknown): string | null {
  return typeof value === 'string' && value !== '' ? value : null;
}

/** One call the instance made, before its result has been folded in. */
interface CallDraft {
  kind: 'call';
  id: string;
  name: string;
  input: unknown;
  result: Block | undefined;
  /** The frame's own structured result, where an edit's hunks live. */
  record: unknown;
  /** The provider state the assistant message before this call carried. */
  providerState?: ProviderState;
}

/**
 * Whether the timeline reads a frame at all, for `dispatchId`.
 *
 * **The carry may not keep the whole page.** A page is thousands of frames and
 * a dispatch's own are tens, so a per-turn carry of everything would only move
 * the walk. This is the reader's interest test and the arms below are where
 * each shape is read, so a frame this drops is one no arm reaches: the
 * instance's own frames under its dispatch id, a heartbeat's beat, the
 * dispatch's own tool_use and roster rows, and the task frames that open or
 * end a call the instance made (which name a tool_use id or a task id, never
 * the dispatch).
 *
 * **A heartbeat is kept for any call**, because the filter reads one frame and
 * cannot know whose call it beats; the reader drops a beat no line carries, so
 * the cost is the frame, not a wrong pulse.
 */
function touches(frame: Frame, dispatchId: string): boolean {
  const parent = str(frame.parent_tool_use_id);
  if (frame.type === 'tool_progress') return parent !== null;
  if (parent !== null) return parent === dispatchId;
  if (frame.type === 'assistant') {
    return blocksOf(frame.message?.content).some(
      (block) => block.type === 'tool_use' && str(block.id) === dispatchId,
    );
  }
  if (frame.type === 'system') {
    return (
      str(frame.tool_use_id) === dispatchId ||
      frame.subtype === 'task_started' ||
      frame.subtype === 'task_updated' ||
      frame.subtype === 'task_notification'
    );
  }
  return false;
}

/**
 * The page's frames the timeline reads, carried across its turns.
 *
 * **A turn's frames are folded once and extended as the turn grows**, the same
 * carry the conversation's own fold keeps (`units.ts`'s `carriedValue`) and
 * for the same reason: the page is walked on every arriving frame while the
 * row is open, and a turn that has not changed costs a lookup rather than its
 * frames. A miss is always correct - the turn is read afresh.
 */
function* dispatchHistory(
  turns: readonly { messages: readonly unknown[] }[],
  dispatchId: string,
): Generator<unknown> {
  const kind = `dispatch:${dispatchId}`;
  for (const turn of turns) {
    yield* carriedValue<unknown[]>(
      turn,
      kind,
      () => [],
      (held, frame) => {
        if (touches(frame as Frame, dispatchId)) held.push(frame);
      },
    );
  }
}

/**
 * A dispatch's own frames off the page's turns, read where they lie.
 *
 * The row's timeline is read on every frame while it is open, so this carries
 * each turn's share rather than walking the page again; the timeline itself is
 * then built from those frames alone, which keeps a result paired with a call
 * an EARLIER turn made.
 */
export function dispatchTimeline(
  turns: readonly { messages: readonly unknown[] }[],
  dispatchId: string,
  live = false,
  vaultAskPending = true,
): DispatchFrames {
  return dispatchFrames(dispatchHistory(turns, dispatchId), dispatchId, live, vaultAskPending);
}

/**
 * The dispatch's own frames, read into what the row draws.
 *
 * `messages` is the frames as the wire carried them - the fold hands the row's
 * timeline these rather than the units, because the units are the
 * conversation's and a dispatched agent's frames are not in them.
 */
export function dispatchFrames(
  messages: Iterable<unknown>,
  dispatchId: string,
  live = false,
  vaultAskPending = true,
): DispatchFrames {
  const lines: (
    | CallDraft
    | { kind: 'prose' | 'thought'; text: string }
    | { kind: 'hook'; batch: HookBatchLeaf }
    | { kind: 'notice'; text: string; mark: string }
    | { kind: 'marker'; notice: Notice }
  )[] = [];
  const at = new Map<string, CallDraft>();
  const beats = new Set<string>();
  /** The task id the CLI assigned a child call, so its ending can be placed. */
  const owners = new Map<string, string>();
  /**
   * The calls the CLI refused on permission grounds, by the call each names.
   *
   * A refusal is not a result, so a refused call may get no settling frame of
   * its own - and the row would draw `no result` over the one thing the
   * reader needs. The refusal settles the call and carries the reason a
   * result body would have supplied.
   */
  const refused = new Map<string, Denial>();
  /**
   * The provider continuation block waiting for the call it continues. It
   * arrives in its own assistant message right before the tool_use it
   * belongs to, so it anchors to the next call the instance makes.
   */
  let providerState: ProviderState | null = null;
  /** What the roster said about each child call, by call id. */
  const tasks = new Map<string, TaskFact>();
  let brief: string | null = null;
  let model: string | null = null;
  let isolation: string | null = null;
  let taskId: string | null = null;
  let depth: number | null = null;
  let taskType: string | null = null;
  let outputFile: string | null = null;

  /**
   * A child call's own task frames, folded onto the call they name.
   *
   * **One reader for both spellings of the parent.** The CLI sends these
   * frames for a backgrounded command unparented, and the server stamps the
   * ones a subagent's command fires with the dispatch that owns the call
   * (session_task's `attribute_dispatch`); read from either side, the call's
   * status and ending must land on the same row.
   *
   * A `task_progress` tick draws no line of its own - the card carries the
   * instance's usage - but it names the call and proves the task is running,
   * which keeps a later ending placeable when the started frame was never
   * seen.
   */
  const foldTask = (frame: Frame): void => {
    const call = str(frame.tool_use_id);
    const task = str(frame.task_id);
    if (
      (frame.subtype === 'task_started' || frame.subtype === 'task_progress') &&
      call !== null &&
      at.has(call)
    ) {
      if (task !== null) owners.set(task, call);
      const held = tasks.get(call);
      tasks.set(call, {
        status: 'in_progress',
        note: held?.note ?? null,
        backgrounded: held?.backgrounded ?? frame.is_backgrounded === true,
      });
    } else if (
      (frame.subtype === 'task_updated' || frame.subtype === 'task_notification') &&
      task !== null
    ) {
      // The frame's own call id first, the roster's link second: a
      // notification whose `task_started` was never seen still names the
      // call it ends, and dropping it would leave that call running.
      const owner = (call !== null && at.has(call) ? call : undefined) ?? owners.get(task);
      if (owner !== undefined) {
        const held = tasks.get(owner) ?? {
          status: 'in_progress' as const,
          note: null,
          backgrounded: false,
        };
        const wire = str(frame.status) ?? str(obj(frame.patch)['status']);
        const summary = str(frame.summary);
        tasks.set(owner, {
          status: taskStatus(wire) ?? held.status,
          // The session fold's own status line: the description a stopped
          // task's ending repeats is not news, so the word the ending
          // carries is, and an unknown status gets no tone at all.
          note:
            frame.subtype === 'task_notification' && summary !== null
              ? taskLine(summary, wire)
              : held.note,
          backgrounded: held.backgrounded,
        });
      }
    }
  };

  for (const raw of messages) {
    const frame = obj(raw) as Frame;
    const parent = str(frame.parent_tool_use_id);

    // The heartbeat names the call it beats for, so it lands on that line.
    if (frame.type === 'tool_progress') {
      if (parent !== null) beats.add(parent);
      continue;
    }

    // A hook summary under the dispatch draws WHERE THE INSTANCE'S OWN STEPS
    // ARE, with the batch whole behind it - the maintainer's rule for #3054: opening a
    // sub-agent shows its steps and its hooks together, never the hooks in the
    // main conversation. The batch is the same shape the session's fold
    // builds, read by the same parser.
    if (frame.type === 'system' && parent === dispatchId) {
      if (frame.subtype === 'stop_hook_summary') {
        lines.push({ kind: 'hook', batch: hookBatchOf(frame, `hooks-${lines.length}`) });
      }
      // **A refusal draws through the call it names.** The call's own row
      // carries the refusal's words, so a line here would say them twice; a
      // refusal whose call is not on the page draws as itself, because a
      // frame that draws nothing is indistinguishable from one that never
      // arrived (rule 25).
      if (frame.subtype === 'permission_denied') {
        const call = str(frame.tool_use_id);
        const words =
          [str(obj(frame)['message']), str(frame.decision_reason)].find(
            (line): line is string => line !== null && line.trim() !== '',
          ) ?? '';
        if (call === null || !at.has(call)) {
          const tool = str(frame.tool_name) ?? 'a tool';
          lines.push({
            kind: 'notice',
            text: `${tool} refused${words === '' ? '' : `: ${words}`}`,
            mark: 'permission_denied',
          });
        } else {
          refused.set(call, {
            mark: 'permission_denied',
            reason: words === '' ? null : words,
          });
        }
      }
      // A command the instance backgrounded carries the dispatch's stamp:
      // its task frames settle the child call here rather than falling
      // through the parented walk, which reads message content alone.
      foldTask(frame);
      continue;
    }

    if (parent === dispatchId) {
      for (const block of blocksOf(frame.message?.content)) {
        if (frame.type === 'assistant' && block.type === 'tool_use') {
          const id = str(block.id);
          const name = str(block.name);
          if (id === null || name === null) continue;
          const draft: CallDraft = {
            kind: 'call',
            id,
            name,
            input: block.input,
            result: undefined,
            record: undefined,
          };
          if (providerState !== null) {
            draft.providerState = providerState;
            providerState = null;
          }
          lines.push(draft);
          at.set(id, draft);
        } else if (frame.type === 'assistant' && block.type === 'text') {
          const text = typeof block.text === 'string' ? block.text.trim() : '';
          if (text !== '') lines.push({ kind: 'prose', text });
        } else if (frame.type === 'assistant' && block.type === 'thinking') {
          // The instance's reasoning, which the session draws as its own row -
          // dropped here it would be the one frame type with no row at all.
          const text = typeof block.thinking === 'string' ? block.thinking.trim() : '';
          if (text !== '') lines.push({ kind: 'thought', text });
        } else if (frame.type === 'assistant' && block.type === 'redacted_thinking') {
          // The provider state the next call continues: anchored to that
          // call's row like the session's fold anchors it. One that never
          // finds a call draws a single line in this expansion (rule 25).
          if (providerState !== null) {
            lines.push({
              kind: 'marker',
              notice: providerStateMarker(providerState.text, providerState.raw),
            });
          }
          providerState = providerStateOf(block);
        } else if (frame.type === 'user' && block.type === 'tool_result') {
          const owner = at.get(str(block.tool_use_id) ?? '');
          if (owner === undefined) continue;
          owner.result = block;
          // The frame's own structured result rides along: an edit's hunks
          // live there and on nothing else, and the session's own fold hands
          // it through for the same reason.
          owner.record = frame.tool_use_result;
          beats.delete(owner.id);
        }
      }
      continue;
    }

    if (parent !== null) continue;

    // The dispatch itself: its input carries the brief, a named model and an
    // isolation request, none of which repeat anywhere else.
    if (frame.type === 'assistant') {
      for (const block of blocksOf(frame.message?.content)) {
        if (block.type !== 'tool_use' || str(block.id) !== dispatchId) continue;
        const input = obj(block.input);
        brief = str(input['prompt']);
        model = str(input['model']);
        isolation = str(input['isolation']);
      }
    }
    // The roster's own facts about the task the dispatch opened: its handle,
    // its depth, its kind, and where its transcript is written. `task_updated`
    // is not read here: it names only the task and never the call.
    if (frame.type === 'system' && str(frame.tool_use_id) === dispatchId) {
      if (frame.subtype === 'task_started') {
        taskId = str(frame.task_id) ?? taskId;
        depth = typeof frame.spawn_depth === 'number' ? frame.spawn_depth : depth;
        taskType = str(frame.task_type) ?? taskType;
      }
      if (frame.subtype === 'task_notification') {
        outputFile = str(frame.output_file) ?? outputFile;
      }
    }

    // A CHILD call's own task frames - the same bookkeeping the session's fold
    // keeps, so a backgrounded call the instance made draws as the work it is
    // rather than as the settled launch ack it was answered with.
    if (frame.type === 'system') foldTask(frame);
  }

  // A block with no following call cannot anchor: the session's own marker
  // row in this expansion, never a refusal line (rule 25). A live instance's
  // walk stops here with a block held one frame before its call, so the line
  // waits for the walk that settles - the same guard the session's fold
  // keeps.
  if (!live && providerState !== null) {
    lines.push({
      kind: 'marker',
      notice: providerStateMarker(providerState.text, providerState.raw),
    });
  }

  return {
    brief,
    model,
    isolation,
    taskId,
    depth,
    taskType,
    outputFile,
    // Each call becomes the session's own tool leaf, built by the same
    // builder the conversation fold uses.
    lines: lines.map((line) => {
      if (line.kind !== 'call') return line;
      const leaf = leafOf(
        line.id,
        line.name,
        line.input,
        line.result,
        line.record,
        tasks.get(line.id),
        // A refusal is the only settling frame such a call gets, so it
        // settles here, and rides the row as the chip and reason the
        // session's own fold gives the same frame.
        refused.has(line.id),
        null,
        refused.get(line.id) ?? null,
        vaultAskPending,
      );
      // The provider state the assistant message before this call carried,
      // anchored to the row the instance made.
      if (line.providerState !== undefined) leaf.providerState = line.providerState;
      return { kind: 'call', leaf };
    }),
    beats,
  };
}
