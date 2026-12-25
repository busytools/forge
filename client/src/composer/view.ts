/**
 * The composer's reads gathered into what its markup wants - the client half of
 * the gather the view this client replaced did across its own render functions.
 *
 * Pure, so a test can build a composer by hand. Nothing here recomputes a state
 * the core already decided: the machine turn, the compaction and the prompt's
 * ask arrive in the record, the take and the notice on this connection's own
 * updates, and a state this module derives is derived from the reader's own
 * doing - what they typed, what they sent, and which seat they are looking at.
 */

import type { Connection } from '../socket';
import type { DictateWire, Lifecycle } from '../wire/home';
import type { SessionSlot } from '../wire/types';
import type { PaletteVoice } from './palette-voice';
import {
  NO_COMPOSER,
  askFrom,
  composerFrom,
  machineInForce,
  type Ask,
  type ComposerState,
  type Notice,
} from './wire';

/**
 * The seat behind this page, as the composer needs it.
 *
 * A blocking state is the seat's rather than the socket's, so the state and the
 * reason it is in one come from the page's own read of the roster: `waking` for
 * a seat nothing has started, and the lifecycle for one that is coming up,
 * failing or on its way out - a boolean cannot tell a spawn from a failure.
 */
export interface SeatRead {
  /**
   * The core's lifecycle, or `null` for a seat the roster does not name.
   *
   * Null and `waking` say the same thing from two sides, and this component
   * treats them as one state rather than letting two fields disagree about it.
   */
  lifecycle: Lifecycle | null;
  reason: string | null;
  /** The roster names no row for this seat, so nothing is running behind it. */
  waking: boolean;
  /**
   * How many prompts this seat is holding, the one on screen included.
   *
   * The core arbitrates the queue, so what a dock can say about the ones behind
   * it is the depth the roster reported - never a queue this client keeps.
   */
  pendingDepth: number;
}

/**
 * What the composer reads of one session's record.
 *
 * A structural subset of the session page's `SessionRecord`: the page owns the
 * subscription and hands the composer the record it already holds, and the
 * fields here are the ones this component reads. They are REQUIRED rather than
 * optional, because a read that arrives as `undefined` draws a dropdown with no
 * rows and reads as a search that found nothing.
 */
export interface ComposerRecord {
  /**
   * The seat this record is for.
   *
   * The page keeps this composer mounted while it hands it one seat's record
   * after another, and between a switch and the new seat's first record the
   * record in hand is the PREVIOUS seat's. Everything a record writes is gated
   * on this matching the seat being shown, so a landing that belongs to the
   * seat being left cannot land in the box being moved to.
   */
  slot: SessionSlot;
  /**
   * What this seat's composer is doing, as the wire sends it.
   *
   * Left as it came rather than narrowed by the page: the take and the notice
   * are the composer's own states, so the component that draws them is the one
   * that narrows them, and no reader upstream has to re-narrow what only this
   * one acts on.
   */
  composer: unknown;
  /**
   * The prompts this seat is holding - a draft leads, then arrival order -
   * or `[]` when nothing waits. The dock draws the front; the ones behind it
   * are what the depth line counts.
   */
  pending_asks: unknown[];
  header: { turn_in_flight: boolean };
  /** The slash commands the CLI last advertised for this seat. */
  slash_commands: unknown;
  /** The subagent types the CLI catalogue names. */
  subagents: unknown;
  /** This seat's working tree, walked once and shared with the cache. */
  file_index: unknown;
  /** The sessions this seat can resume, newest first, which `/resume` offers. */
  resume_sessions: unknown;
}

/**
 * What the composer is handed, which is what the session page's `composer`
 * snippet renders with.
 *
 * The connection is narrowed to what this component uses of one: it sends
 * commands, it hears the refusals that come back, and it reads a seat's own
 * store where a decision needs the state as it is now rather than as the
 * record last drew it. A page handing it a whole `Connection` satisfies that
 * structurally.
 */
/**
 * The socket, as the composer and its panel use it: commands and drafts
 * through `dispatch`, and - since dictation moved to this side - the two a
 * take reads (`status`, `onStatus`), the binary path (`frame`) and the
 * settings the axes reset to. The panel reads the models subject through
 * `subscribe` and `unsubscribe`, and switches nothing.
 */
export type ComposerConnection = Pick<
  Connection,
  | 'dispatch'
  | 'onMessage'
  | 'store'
  | 'settings'
  | 'status'
  | 'onStatus'
  | 'frame'
  | 'subscribe'
  | 'unsubscribe'
  | 'claimVaultEnrolment'
>;

export interface ComposerProps {
  record: ComposerRecord;
  slot: SessionSlot;
  connection: ComposerConnection;
  seat: SeatRead;
  /**
   * The server's refusal of this seat's read, which for a seat means it holds
   * no session. The terminal door reads it: a terminal opened there would run
   * with no record for the page to draw.
   */
  refused: string | null;
  /**
   * Whether this install can dictate at all.
   *
   * A home read rather than a session one - the engine is process-wide - so
   * whoever mounts the composer states it from the home wire. **Required, and
   * that is the point**: it was optional first, which is how the mount came to
   * draw no mic for a whole round without anything failing. A control this
   * install cannot honour is worse than none, but a silent default is worse
   * than both.
   */
  dictation: boolean;
  /**
   * Whether this install can speak replies aloud: `[tts] enabled`, stated
   * from the home wire for the same reason as `dictation` - a control the
   * install cannot honour is worse than none, and a silent default is worse
   * than both.
   */
  voice: boolean;
  /**
   * Whether this seat's first conversation page is still out.
   *
   * **The page hands it down from the conversation the column is folding**, and
   * the composer draws it as a hold: nothing can be typed until the page lands,
   * so it takes the one body slot rather than a row above a live field. A send
   * made before the page lands still draws as the reader's own row in the
   * column, so its words are never lost.
   */
  reading: boolean;
  /**
   * Whether the command palette is open over this composer: the palette's
   * search box then owns the page's take and its landing.
   */
  paletteOpen?: boolean;
  /**
   * The palette's hand-up of this composer's dictation, so the page's one take
   * serves its search box too.
   */
  onpalettevoice?: (voice: PaletteVoice | null) => void;
}

/**
 * Whether dictation is on offer: on, and every declared model LOADED.
 *
 * `enabled` is carried rather than inferred from an empty model list, because
 * that list is empty both for a switched-off `[dictate]` and for a snapshot
 * taken before the models loaded - so both are read and neither is assumed.
 *
 * **A model is loaded when it is `ready`, which is the same reading the home's
 * own card takes** (`home/view.ts` counts `state === 'ready'` and calls the
 * install ready only when every model is). Anything less draws a mic whose
 * click dispatches a `dictate_stream` the core cannot honour, because the engine
 * is parked only when the whole set loaded. The mic still arrives - the page
 * re-reads the home when `DictateAvailability` lands - so the wait is a delay
 * rather than an absence.
 */
export function dictationOffered(dictate: DictateWire): boolean {
  const models = dictate.snapshot.models;
  return dictate.enabled && models.length > 0 && models.every((model) => model.state === 'ready');
}

/**
 * An empty record for a seat whose own read has not landed yet.
 *
 * The page draws the composer as soon as a seat is shown rather than after its
 * first read: the absent box was a read round-trip long, measured at 128 ms on
 * a cold open (2026-10-09). Nothing here is a claim about the seat - the
 * composer narrows `NO_COMPOSER` to the idle box and every list is empty. It
 * fills in when the seat's own record lands, which is where the turn's own
 * state comes from.
 */
export function emptyComposer(slot: SessionSlot): ComposerRecord {
  return {
    slot,
    composer: NO_COMPOSER,
    pending_asks: [],
    header: { turn_in_flight: false },
    slash_commands: undefined,
    subagents: undefined,
    file_index: undefined,
    resume_sessions: undefined,
  };
}

/** The composer's own state, read off the record the page handed it. */
export function composerState(record: ComposerRecord): ComposerState {
  return composerFrom(record.composer);
}

/**
 * The prompt the dock draws: the front of the seat's queue, which is the
 * core's answer and never the client's. A parallel batch parks several at
 * once, and the front is the oldest - the same rule the view this client
 * replaced applied to its queue.
 */
export function pendingAsk(record: ComposerRecord): Ask | null {
  return askFrom(record.pending_asks[0]);
}

/**
 * A state that replaces the box entirely: the seat is not taking input, and
 * this is why.
 *
 * The order is the one a reader has to be told, kept from the view this client
 * replaced: a seat that is failing is told that first, a seat nothing has
 * started cannot tell whether a session is coming up or never will, and a
 * machine turn - forge's handoff or the CLI's compaction - is the more specific
 * truth about a turn the reader sent.
 *
 * **Every narrative hold draws the same way**: one line with the sweep moving
 * through its words, and only the text changing. The error state carries its
 * own tone instead, because it is not progress.
 */
interface Blocker {
  line: string;
  /** What to do about it, when there is something to do. */
  sub: string | null;
  /** Whether the line reports a failure rather than a wait. */
  bad: boolean;
  /** Whether the line carries the wait, sweeping through its words. */
  shimmer: boolean;
  /** Whether the line is a live region, announced as it appears. */
  status?: boolean;
}

/** The line the box's own key hints draw, where the mockup draws them. */
export const SIGN_IN_FALLBACK = 'Run `claude auth login` in another terminal to authenticate';

/** A stated stop carries no motion and no error tone. */
const STOPPED: Pick<Blocker, 'bad' | 'shimmer'> = { bad: false, shimmer: false };

/**
 * The reason the seat takes no input, or `null` when it does.
 *
 * `command` is the slash command the reader sent and the turn still working on
 * it, the same rule the view this client replaced applied: a long command is a
 * wait the reader caused, and naming it is what tells them what they are
 * waiting for.
 *
 * **A conversation whose first page is still out holds the box like any other
 * wait.** The reader has nothing to answer until the page lands, so the read
 * wait takes the body rather than a row above it: a line that came and went
 * above the field grew the composer and shrank it again (the maintainer, 2026-11-03).
 * It is the last hold, because a machine turn or a command the reader sent is
 * the more specific truth about what they are waiting for. A parked ask still
 * wins, because the dock is the body when one waits, and a take in flight is
 * the reader's own row - the hold would hide it with nowhere else to draw.
 */
export function blocked(
  seat: SeatRead,
  composer: ComposerState,
  command: string | null,
  orchestrator: boolean,
  askPending: boolean,
  reading: boolean,
): Blocker | null {
  // Sign-in keeps its box: the hint above it is where the reader is told.
  if (seat.lifecycle === 'AuthRequired') return null;
  if (seat.lifecycle === 'Failed') {
    return {
      line: 'Input disabled due to error',
      sub: seat.reason ?? 'Quit forge and start it again to recover this session.',
      bad: true,
      shimmer: false,
    };
  }
  // A seat with no lifecycle is one nothing has started, which is the same
  // state `waking` names - so the two cannot draw different reasons for it.
  // AN ORCHESTRATOR in that state is being woken: opening its page dispatches
  // the spawn, so the one line it owns is the wake - where a thread's seat
  // has no spawn coming, and its line keeps saying so (#1712's follow-up).
  if (
    seat.waking ||
    seat.lifecycle === null ||
    seat.lifecycle === 'Sleeping' ||
    seat.lifecycle === 'LoggedOut'
  ) {
    if (orchestrator) {
      return { line: 'Waking up agent...', sub: null, bad: false, shimmer: true };
    }
    return {
      line: 'not running',
      sub: seat.reason ?? 'this seat has no session behind it',
      ...STOPPED,
    };
  }
  if (seat.lifecycle === 'Spawning') {
    return { line: 'Waking up agent...', sub: null, bad: false, shimmer: true };
  }
  // **A parked ask outranks the machine turn.** Both machine turns are
  // ordinary tool-using turns - the judgment turn writes memory files and
  // stops processes - so they raise permission asks, and this composer is the
  // only surface that answers them. A machine line drawn over one would wedge
  // the seat: the dock could not draw, the CLI would wait for an answer nobody
  // can give, and the handoff would never end.
  const machine = machineInForce(composer);
  if (machine !== null && askPending) return null;
  // **A machine turn takes the box and says which one it is.** Both are turns
  // the reader cannot type into: forge's own judgment prompt, which replaces
  // the seat when it ends, and the CLI's compaction. The draft survives on the
  // box's own state and comes back with the field.
  if (machine === 'handoff') {
    return { line: 'handing this session over', sub: null, bad: false, shimmer: true };
  }
  if (machine === 'compacting') {
    return { line: 'compacting this session', sub: null, bad: false, shimmer: true };
  }
  if (command !== null) {
    return { line: `Running ${command}`, sub: null, bad: false, shimmer: true };
  }
  // **The read wait is the last hold.** Nothing can be typed until the page
  // lands, so a line above a live field is a row that comes and goes for no
  // answer - but a parked ask is the dock and a take in flight is the
  // reader's own row, and either takes the body instead.
  if (reading && !askPending && composer.take === null) {
    return {
      line: 'Reading the conversation...',
      sub: null,
      bad: false,
      shimmer: true,
      status: true,
    };
  }
  return null;
}

/** What a take says when it landed only part of what was said. */
export const TRUNCATED = 'this is what fitted · part of the take is missing';

/**
 * The line a notice draws, or `null` when it draws words instead.
 *
 * A take that landed draws its words in the box rather than a line about them,
 * the same rule the view this client replaced applied: the words ARE the
 * notice. One that landed an incomplete take says so as well, because the
 * reader has to know the take was cut rather than that they stopped speaking -
 * but that row is owed only by the box the words went into, since anywhere
 * else it is a note about words that are not there. `holdsWords` is that box's
 * own answer, and each surface works it out for itself: the composer from its
 * arm and its memory of the words placed, the review and document pages from
 * their own landing's `holds`.
 */
export function noticeLine(
  notice: Notice | null,
  holdsWords: boolean,
): { tone: string; text: string } | null {
  if (notice === null) return null;
  if (notice.kind === 'line') return { tone: notice.tone, text: notice.text };
  if (!holdsWords) return null;
  return notice.truncated ? { tone: 'warn', text: TRUNCATED } : null;
}

/**
 * What one draft ending says, drawn where the dock stood.
 *
 * The dock is the reader's answer being asked for; when the draft leaves the
 * core without their answer, this is the only thing that says what became of
 * it. A draft is answered by its own id in whichever view, so "another view"
 * is the honest subject: this one did not answer it, or its dock would be
 * gone by its own doing.
 */
export function draftEndingLine(ending: unknown): { tone: string; text: string } {
  if (ending === 'abandoned') {
    return { tone: 'q', text: "The Slack draft's asking session went away." };
  }
  if (ending === 'sent_back') {
    return {
      tone: 'q',
      text: 'The Slack draft was sent back with feedback in another view.',
    };
  }
  const answered = enumField(ending, 'answered');
  if (answered !== undefined) {
    return {
      tone: 'q',
      text:
        enumField(answered, 'approved') === true
          ? 'The Slack draft was posted from another view.'
          : 'The Slack draft was declined in another view.',
    };
  }
  // An ending this client is older than still means the draft is gone, and
  // saying less than that would leave the dock's disappearance unexplained.
  return { tone: 'q', text: 'The Slack draft is no longer waiting.' };
}

/**
 * What one held configuration write's ending says, drawn where the dock
 * stood - the draft line's own twin, and the same subject: this view did not
 * answer it, or its dock would be gone by its own doing. The words name the
 * write rather than a Slack draft, which shares the ending's wire shape.
 */
export function settingsWriteEndingLine(ending: unknown): { tone: string; text: string } {
  if (ending === 'applied') {
    return { tone: 'q', text: 'The config write was applied from another view.' };
  }
  if (ending === 'declined') {
    return { tone: 'q', text: 'The config write was declined in another view.' };
  }
  if (ending === 'abandoned') {
    return { tone: 'q', text: "The config write's asking session went away." };
  }
  const refused = enumField(ending, 'refused');
  if (refused !== undefined) {
    // `applied` is emitted only after the writer landed the edit, so an
    // approval that failed reads here with the writer's own words.
    const message = enumField(refused, 'message');
    return {
      tone: 'warn',
      text:
        typeof message === 'string' && message !== ''
          ? `The config write was approved but did not land: ${message}`
          : 'The config write was approved but did not land.',
    };
  }
  // An ending this client is older than still means the write is gone, and
  // saying less than that would leave the dock's disappearance unexplained.
  return { tone: 'q', text: 'The config write is no longer waiting.' };
}

/**
 * What one held vault call's ending says, drawn where the dock stood - the
 * config write's own twin, naming the call rather than the write.
 */
export function vaultAskEndingLine(ending: unknown): { tone: string; text: string } {
  if (ending === 'approved') {
    return { tone: 'q', text: 'The vault call was approved from another view.' };
  }
  if (ending === 'sent_back') {
    return { tone: 'q', text: 'The vault call was sent back with a note in another view.' };
  }
  if (ending === 'declined') {
    return { tone: 'q', text: 'The vault call was declined in another view.' };
  }
  if (ending === 'abandoned') {
    return { tone: 'q', text: "The vault call's asking session went away." };
  }
  // An ending this client is older than still means the call is gone, and
  // saying less than that would leave the dock's disappearance unexplained.
  return { tone: 'q', text: 'The vault call is no longer waiting.' };
}

/**
 * What one browser hand-off ending says, drawn where the dock stood - the
 * draft line's own twin, and the same subject: this view did not answer it,
 * or its dock would be gone by its own doing.
 *
 * `answer` is the core's own answer shape: the ending under its tag, and the
 * source and client that produced it beside it.
 */
export function handOffEndingLine(answer: unknown): { tone: string; text: string } {
  const kind = enumField(enumField(answer, 'ending'), 'type');
  if (kind === 'done') {
    return { tone: 'q', text: 'The browser hand-off was settled in another view.' };
  }
  if (kind === 'not_now') {
    return { tone: 'q', text: 'The browser hand-off was left for later in another view.' };
  }
  if (kind === 'feedback') {
    return { tone: 'q', text: 'The browser hand-off was settled with a message in another view.' };
  }
  if (kind === 'abandoned') {
    return { tone: 'q', text: "The browser hand-off's asking session went away." };
  }
  // An ending this client is older than still means the hand-off is gone, and
  // saying less than that would leave the dock's disappearance unexplained.
  return { tone: 'q', text: 'The browser hand-off is no longer waiting.' };
}

/** One field of an externally tagged enum's variant, or `undefined` for a unit variant. */
function enumField(value: unknown, name: string): unknown {
  return typeof value === 'object' && value !== null
    ? (value as Record<string, unknown>)[name]
    : undefined;
}

/**
 * A take's words at the end of the draft, which is where the reader was about
 * to type.
 *
 * Ported from the view this client replaced, whitespace rule included: words
 * go straight onto a draft that already ends in space, so a take after a
 * newline does not open with one.
 */
export function joined(draft: string, words: string): string {
  if (draft === '' || /\s$/.test(draft)) return `${draft}${words}`;
  return `${draft} ${words}`;
}
