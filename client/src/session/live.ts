/**
 * The session over a live connection: the record it is answered with, and the
 * update it applies to it.
 *
 * **The update is the news, and it is already everything a page needs.** The
 * view this client replaced applied each variant to the state it held, which
 * is why it kept up with a busy seat that this page used to fall behind:
 * answering every update with a read is a full encode on the server - the
 * transcript re-folded into turns, the process tree walked, the working tree
 * scanned - so the page ran further behind the busier the seat was. A read is
 * for a cold load, a reconnect and a seat swap. Three slices have no frame of
 * their own - `reviews`, `tree_reviews` and `resume_sessions` - and they do
 * not need one: the server watches what moves them and answers with a seat
 * patch, which this fold applies exactly as it applies a read. The seat's
 * `diff` is not a patch field: a review-scoped answer supplies it, an
 * ordinary answer carries `null` and leaves the held value while the review
 * page holds the seat.
 *
 * The subject is the SEAT, and the connection routes an update to it by the
 * slot the update carries, so a store's contents are this seat's and nothing
 * else's.
 *
 * **A visited seat is subscribed for the life of the connection, and its
 * RECORD is kept with it.** The first page to draw a seat opens the
 * subscription - its own answer is the whole record - and leaving no longer
 * gives it back, so every frame keeps folding into a record that is current
 * the moment the seat is drawn again. Three things release it: its session
 * ending (`releaseSeat`), the connection closing, and the server refusing the
 * seat. **Showing a seat is a
 * separate message**, sent by the route, and that is what spends a seat's
 * marks; the subscription spends nothing.
 */

import { writable, type Readable, type Writable } from 'svelte/store';

import { conversationsFor, places, releaseConversation } from '../chat/conversations';
import { abandonAsks } from '../ask-ledger';
import { changeLine } from '../chat/change';
import { outputs } from '../chat/outputs.svelte';
import { git, vcsLine } from '../chat/git.svelte';
import { forgetRun } from '../composer/landing';
import { cannotPaint } from '../paint';
import {
  seatOfSubject,
  slotOf,
  subjectKey,
  type AskEvent,
  type SessionUpdate,
  type Subject,
} from '../protocol';
import { report, type Connection, type ConnectionStatus } from '../socket';
import type { Store } from '../stores';
import type { SessionSlot } from '../wire/types';
import { applyTake, applyUpdate, IGNORED, isTakeUpdate, REPLACES, variantOf } from './apply';
import { cover as coverRanges, filled as fillRanges, type Range } from './stream';
import { patchRecord, sessionFrom, type SessionRecord } from './wire';

/** What the session page has to draw from, and why it has nothing when it does not. */
export interface SessionRead {
  wire: SessionRecord | null;
  /** The server's own words for turning the subscription down, or `null`. */
  refused: string | null;
  /**
   * Whether the read that produced `wire` was the review page's own.
   *
   * **A record read by any other page has not checked its diff's base**, so a
   * page that says "could not be refreshed" off one is naming a refresh that
   * never ran. Only a record a review read answered may draw that line.
   */
  review: boolean;
  /**
   * Whether `wire.diff` came from an answer the frames outran: the absorb
   * kept the frames' newer stamp (branch, default branch, chain, measured
   * base) and took the answer's diff, so the diff is older than the stamp
   * beside it. The record's stamp becomes this seat's baseline anyway: the
   * page asks once for a fresh review read, and the fresh answer carries the
   * same stamp and asks nothing more.
   */
  outran?: boolean;
  /**
   * Patches the socket could not place for this seat, held for the page to
   * say so (rule 25): a frame this client cannot read is drawn as itself
   * rather than dropped in silence.
   */
  heldPatches?: unknown[];
  /**
   * The first answer is still on its way - a fresh subscribe, or a seat
   * replacement that reset the store. A patch held now is spent by that
   * answer, so the page withholds the unread-update line while the answer is
   * due; the record it draws stays the one it had.
   */
  loading?: boolean;
  /**
   * The stream skipped a version: the record stays drawn, and this says it
   * may be a beat behind while one whole read lands.
   */
  resyncing?: boolean;
}

const NOTHING: SessionRead = { wire: null, refused: null, review: false };

/**
 * The ask lifecycle listener the transports report to the ordering layers.
 *
 * The transport slice declares `onAsk` on `Connection`; the type is repeated
 * here so this module compiles against the ordering slice alone.
 */
interface AskSource {
  onAsk(listener: (event: AskEvent) => void): () => void;
}

/**
 * One seat, held by the client rather than by the page drawing it.
 *
 * The view is here rather than in the page so that coming back is free: a
 * store keeps the value it was last given, so the next subscriber is handed it
 * with nothing asked of the server.
 */
interface Seat {
  readonly view: Writable<SessionRead>;
  /**
   * The record as it is held, which is what an update is applied to.
   *
   * Held beside the store rather than read back out of it: the reducer needs
   * the value before this one, and a store is what a page reads, not a place
   * to compute from.
   */
  wire: SessionRecord | null;
  /**
   * Whether `wire` still holds the previous occupant's record.
   *
   * **An anchor or a numbered seal can move the seat to another occupant
   * before the new record lands.** While this is set, record-backed frames
   * are frozen by variant regardless of their number (the shell's folded
   * record carries them and they advance no sequence); take frames are held
   * in `heldTakes`; record-ignored variants and `voice_audio` are skipped
   * unconditionally (other listeners on the connection receive frames from
   * the connection fanout independently, so nothing is dropped for them);
   * only non-record-backed moments (`mcp_operation_error`) and unknown
   * variants are held in `heldMoments`, and both held kinds replay on the
   * fresh record; replacement frames still pass through; patches are
   * dropped; and the fresh record clears the mark in `publish` (a refusal
   * leaves it set).
   */
  wireStale: boolean;
  /**
   * Whether the seat is unanchored: an active `seat_range` refusal reset the
   * run without knowing where the stream now stands, so the next frame is not
   * a successor of anything and must not be sequenced, drawn or asked for
   * against the record in hand.
   *
   * **Mirrors the ordering gate's unanchored state.** While this is set,
   * record-backed frames are frozen (the highest numbered frame seen is
   * counted in `unanchoredSeen`), takes, moments and patches are held rather
   * than dropped, and no range ask goes out. A tracked same-epoch answer that
   * does not reset the run anchors the seat at its own count, owes back the
   * frozen stretch above that encode point, and replays the held takes,
   * moments and patches in arrival order. A handoff, fresh
   * replacement/catch_up or seat anchor resets the seat anchored at its own
   * epoch and count, owes the frozen stretch above that count, and clears the
   * held entries without replaying them. A numbered seal resets the seat
   * anchored and clears the held entries and the seen count without owing or
   * replaying. A stale page answer (`provenance.fresh === false`) or an
   * untracked provenance-less snapshot leaves it unanchored; a stale page
   * answer that spends the refusal's read asks again on the beat (or serves a
   * latched want), never in a tight loop. The record the seat holds is
   * treated as stale for frames without being marked `wireStale`, so a
   * same-epoch fresh answer still adopts and clears it.
   */
  unanchored: boolean;
  /**
   * The highest number this seat saw frozen while `unanchored` (a numbered
   * frame or a `seat_frames` repair), cleared on every run reset and spent by
   * the anchoring event that owes it.
   *
   * **A refused seat freezes numbered frames without drawing or applying
   * them.** Once a same-epoch anchoring event names the seat's encode point,
   * everything above that point that was seen while unanchored is missing
   * from the record and is owed back as a range ask; a different epoch drops
   * the count.
   */
  unanchoredSeen: number;
  /**
   * Take lifecycles that arrived while `wire` was stale or the seat was
   * unanchored, oldest first, waiting for the fresh record to land.
   *
   * **Coalesced by take, not a raw frame FIFO.** A live take streams
   * `dictate_level` at 20Hz, so a frame cap evicted `dictate_started` and
   * replayed the tail onto a record with no take to fold it onto. Repeated
   * level frames per take keep only the newest, and past `HELD_TAKES_CAP`
   * the oldest whole take lifecycle is evicted, reported once per overflow
   * episode with the seat's slot rather than dropped in silence. Each
   * lifecycle is tagged with the `epoch` current when it was buffered, and
   * each frame carries the per-seat arrival order that puts it beside
   * `heldMoments` and `heldPatches` in `publish`: the replay is a merge of
   * all three kinds (takes, moments and patches) in arrival order, and only
   * entries whose tag matches the fresh record's occupant replay.
   */
  heldTakes: HeldTake[];
  /**
   * Non-record-backed updates that arrived while `wire` was stale or the
   * seat was unanchored, waiting for the fresh record to land.
   *
   * **The record does not rebuild these** - `mcp_operation_error` and
   * variants this client does not know - so they replay in `publish`, merged
   * with the held takes and patches in arrival order. Record-backed variants
   * are frozen by variant, and record-ignored variants and `voice_audio` are
   * skipped unconditionally: other listeners on the connection receive frames
   * from the connection fanout independently, so nothing is dropped for them.
   * Each is tagged with the `epoch` current when it was buffered and the
   * per-seat arrival order; `publish` replays only the ones whose epoch tag
   * matches the fresh record's occupant, dropping the rest. **Bounded:** past
   * `HELD_MOMENTS_CAP` the oldest entry is evicted and reported once per
   * overflow episode rather than dropped in silence.
   */
  heldMoments: HeldMoment[];
  /**
   * Seat patches that arrived while the seat was unanchored, waiting for the
   * anchoring record to replay them onto.
   *
   * **A patch carries no number or epoch of its own**, so each is tagged with
   * the `epoch` current when it was buffered and the per-seat arrival order;
   * `publish` replays only the ones whose epoch tag matches the fresh record's
   * occupant and drops the rest. **Bounded:** past `HELD_MOMENTS_CAP` the
   * oldest entry is evicted and reported once per episode.
   */
  heldPatches: HeldPatch[];
  /**
   * The server's own words for turning the subscription down, or `null`.
   *
   * Beside the record because the store carries the two as one value, and a
   * frame's publish states no refusal of its own.
   */
  refused: string | null;
  /** The connection's own store for the subject, which a read is read from. */
  held: Store | null;
  /** What the seat is subscribed as: a later reader that can answer raises it. */
  answering: boolean;
  /**
   * Whether the reads this seat wants are the review page's own.
   *
   * **Held on the seat rather than asked once**, because a want is not one
   * ask: a read dropped for one in flight, a reconnect's own re-subscribe and
   * a want served when an answer lands are all asks the page did not get to
   * choose, and each must carry the same kind of read or the page ends up
   * reporting a refresh that never ran. Keyed to the seat (and so to its slot), so a
   * review page moving to another seat does not find its predecessor's want.
   *
   * A page that stops holding the seat clears it: the next ordinary ask then
   * carries an ordinary read.
   */
  review: boolean;
  /** Whether the ask in flight was a review read, for the answer to carry. */
  askingReview: boolean;
  /** Whether the record in hand came from a review read. */
  readReview: boolean;
  /** Whether the record in hand's diff came from an outrun absorb. */
  outran: boolean;
  /**
   * A read wanted while one was already in flight, with the one-shot scope it
   * asked for (`{}` for the seat's own).
   *
   * An answer is the whole record and was encoded before this want, so it
   * cannot serve it: the ask is made again when the answer lands - **as the
   * read that was wanted**, because a notice-driven want is an ordinary
   * record and re-issuing it as the seat's review read would put a fetch
   * behind it that nobody asked for.
   */
  wanted: { review?: boolean; replace?: string | null } | null;
  /**
   * The occupant an in-flight read was asked for by a REPLACES frame.
   *
   * `undefined` when an ordinary read is in flight, `null` when the frame
   * that asked it named no occupant (`spawning`), and the occupant id
   * otherwise. A burst of REPLACES frames for one swap joins the read it set:
   * `spawning` then `connected` is one replacement, not two.
   */
  replaceFor: string | null | undefined;
  /**
   * The generation the replacement read in flight was sent under.
   *
   * A numbered seal bumps the generation before its burst's second frame joins
   * the read: an ask sent before the seal cannot answer for the new run, so it
   * is never joined and the new occupant's read is asked once its answer lands.
   */
  askingGeneration: number | null;
  /**
   * The wire ask id the `asking` wait belongs to: the newest subscribe ask
   * sent for the seat while the wait is open (a transport renewal ask
   * retargets it).
   *
   * A separate older ask's answer can land mid-flight (a pre-reset ask whose
   * mark outlived a handoff or reset); clearing `asking` for that wait would
   * let a wanted read launch a second whole encode beside the live ask.
   * **The newest ask's answer ends the wait and clears `askingAsk` with it**;
   * an older current-generation answer keeps the wait, retargeted to the
   * newest current-generation mark still pending (or ended when none
   * remains). A superseded ask's loss leaves the wait on the renewal; the
   * renewal's own loss ends it, and a lost ask with no current-generation
   * mark left ends it too. A stale page answer (`provenance.fresh === false`)
   * consumes its mark and ends or retargets the wait the same way, then
   * serves a latched want when no current-generation ask remains; an
   * unattributable answer ends it on an anchored seat, while on a refused
   * unanchored seat it keeps the wait and its pending mark for the tracked
   * ask, ending it only when no current-generation mark remains (then serving
   * a latched want or arming the retry beat). A handoff, a fresh
   * replacement/catch_up, a subscribe refusal or untaken subscription, a
   * socket drop and the seat's release end it as well. The mark itself stays
   * across a reset as pre-reset until its own answer or loss consumes it.
   */
  askingAsk: number | null;
  /**
   * Whether an ask of ours is in flight.
   *
   * **A wanted record is recorded at the moment it is wanted.** A read is the
   * whole server encode - hundreds of milliseconds on a busy seat - so one is
   * often in flight when something replaces the record, and that answer was
   * encoded from the state before it. Reading a flag at the answer instead
   * would take whatever landed as the new record, which is how the previous
   * occupant's conversation came to be drawn as this one's. So a replacement
   * wanted while an answer is in flight is asked for again rather than
   * assumed.
   *
   * Three things want a whole record: the first read, a reconnect (the
   * subscription is re-made, so its snapshot is the server's account of where
   * the seat is now), and a seat that spawned, connected or took a new
   * occupant.
   */
  asking: boolean;
  /**
   * The occupant whose frames this seat's record is built from: the epoch its
   * sequence belongs to.
   *
   * **Every numbered frame of a seat's stream is numbered on that seat's own
   * counter, and an occupant change starts the count again at 1** (the
   * `Dictate*` take family and `VoiceAudio` cross unsequenced). So the id is
   * what tells a frame from another epoch - which the client must wipe rather
   * than merge - from a gap in this one, which is repair it can ask for.
   */
  epoch: string | null;
  /**
   * The newest number this seat has applied.
   *
   * **One number where a count and a baseline used to be.** A frame whose
   * number is the successor applies; one ahead of it is a gap to ask for;
   * one behind it is a frame already drawn. And a whole-read answer carries
   * the number its own stream had reached, so an answer older than the
   * frames already applied is refused rather than walking the record back.
   */
  lastSeq: number;
  /**
   * The newest number this seat has SEEN, applied or held above a hole.
   *
   * **What tells an answer the stream has outrun.** A frame held above a hole
   * has not been applied, so it moves `lastSeq` only when its repair lands -
   * and an answer encoded before it would read as current against `lastSeq`
   * alone. This is the sighting, not the drawing.
   */
  seen: number;
  /**
   * The numbered repository events already noted on the strip in the current
   * numbering run, as sorted, merged spans.
   *
   * **Only frames carrying `vcs_state_changed` or `code_change_published`
   * are recorded**; ordinary chat rows never touch the list. A numbered
   * repository event is a duplicate when its span overlaps one already
   * noted, so a frozen duplicate while `wireStale`, a repair or a hold-cap
   * release cannot note the same event twice, while a lower-numbered event
   * delivered out of order still notes. **Bounded:** the oldest span is
   * dropped past `NOTED_REPO_EVENTS_CAP`. Unnumbered events note directly
   * without being recorded. Cleared on every run reset.
   */
  notedRepoEvents: Range[];
  /**
   * Bumped by every run reset - a numbered seal, a seat anchor, a handoff or
   * fresh replacement/catch-up snapshot, an occupant change, a restarting
   * answer, and an active `seat_range` refusal. Marks and range-ask entries
   * from before a reset carry an older generation and are refused.
   */
  generation: number;
  /**
   * The subscribe asks in flight, keyed by the wire ask id.
   *
   * Each records the generation and `seen` position at the moment the ask
   * went out; the answer carrying its ask id consumes exactly that mark. A
   * mark from an older generation is a pre-reset ask and is never adopted.
   * A new ask never clears an older mark.
   */
  marks: { ask: number; generation: number; seen: number }[];
  /**
   * The outstanding range asks, mapped to the generation they were sent
   * under. A `seat_range` refusal is active only when its ask id is here at
   * the current generation; an answered or cancelled ask removes its entry.
   */
  rangeAsks: Map<number, number>;
  /**
   * The stretches this record has SEEN but never applied, sorted and merged.
   *
   * **A hole can open above another**, so one range is not enough: a frame
   * minted past a held run books the stretch between them too (#2564), and a
   * later answer fills only the range it carries. Each is asked once, when it
   * is booked, and a number inside one is drawn however far `lastSeq` has
   * travelled - a hold-cap flush can carry the record past a hole whose
   * frames were never drawn.
   */
  owed: Range[];
  /**
   * Frames that arrived above an owed range, waiting for it to fill.
   *
   * **Held rather than drawn.** A repaired user row applied after the
   * assistant frames that streamed past it opens a turn of its own at the
   * foot, so a frame waits until its number is the drawn run's successor and
   * then draws in sequence with it.
   */
  repairHeld: { seq: number; span: number; update: SessionUpdate }[];
  /** Release the seat because its session ended: see `end`. */
  end: () => void;
  /**
   * Open the seat's subscription: see `open`.
   *
   * **On the seat rather than a closure the caller could reach**, because the
   * role escalation happens outside this factory - and a bare `open()` out
   * there is the DOM global, which is a blank tab rather than a subscribe.
   */
  open: () => void;
  /** Ask for the record again: see `reread`. */
  reread: (options?: { review?: boolean; replace?: string | null }) => void;
  /** Write the view as it stands: see `flush`. */
  paint: () => void;
}

/** One take frame held while the record is stale, with its arrival order. */
interface HeldFrame {
  /** The per-seat arrival order shared with `heldMoments` and `heldPatches` for the replay merge. */
  order: number;
  update: SessionUpdate;
}

/** One take's held frames while the record is stale, in arrival order. */
interface HeldTake {
  /** The `seat.epoch` current when this lifecycle was buffered. */
  epoch: string | null;
  /**
   * The generation the take's frames name, or `undefined` when they name
   * none (`apply.ts`'s `ofThisTake` treats an absent generation as the live
   * take).
   */
  generation: unknown;
  frames: HeldFrame[];
}

/** One non-record-backed update held while the record is stale. */
interface HeldMoment {
  /** The `seat.epoch` current when this update was buffered. */
  epoch: string | null;
  /** The per-seat arrival order shared with held take frames and patches for the replay merge. */
  order: number;
  update: SessionUpdate;
}

/** One seat patch held while the record is unanchored. */
interface HeldPatch {
  /** The `seat.epoch` current when this patch was buffered. */
  epoch: string | null;
  /** The per-seat arrival order shared with held takes and moments for the replay merge. */
  order: number;
  data: unknown;
}

/**
 * The seats this client has visited, by the connection they were subscribed on
 * and by the seat's own key.
 *
 * **Keyed by the key rather than by the subject**: a seat's subject is an
 * object, and the one the server answers with is a different object that says
 * the same thing, so a registry keyed on the object itself never matches and
 * every visit would subscribe afresh.
 *
 * **Keyed by the connection as well**, because a subscription lives on one
 * socket: a client that moved to another address holds a seat on each, and a
 * record held under the old one is not the new one's to draw. A seat goes with
 * the connection it was made on when that connection closes (`release`).
 */
const SEATS = new WeakMap<Connection, Map<string, Seat>>();

/**
 * How long a publish waits for a paint before it goes out anyway.
 *
 * `requestAnimationFrame` is the coalescer, not the guarantee: a scheduled
 * callback that never fires - whatever lost it, which is nothing this code
 * can know - must not leave the record dead, rows folded and never drawn. A
 * painting page clears the deadline long before it: a frame is 16ms at 60Hz
 * and this is a quarter second.
 *
 * **And the deadline is a STAMP, not only a timer, because a suspended page
 * loses both callbacks together** (#2132): the armed-at time is kept, the
 * next update past this flushes what the paint never did, and a return to
 * the page flushes with no update at all (`wake`).
 */
const PAINT_WATCHDOG_MS = 250;

/**
 * How long a refused seat waits before a page showing it asks again.
 *
 * **Nothing arrives to resolve a refusal, so the page has to ask.** A seat's
 * read is refused while the transport's copy is behind the number an answer
 * would carry - a seal the fold has not applied yet (#2446, #2514) - and the
 * fold catching up is transport state that emits no frame. The
 * refused seat is watched by nobody, so no frame could carry the cue either,
 * and the re-ask is what finds the answer ("asking again may find it", as a
 * refused `more` already says).
 */
const REFUSED_RETRY_MS = 2_000;

/**
 * How many frames one seat holds above a hole before it draws them unordered.
 *
 * The hold is the repair's round trip, so it is a handful of frames in every
 * ordinary case; the cap is what keeps a repair whose answer never comes - or
 * a burst far larger than the hole - from growing without bound, and its
 * fallback is the arrival order the hold replaced.
 */
const REPAIR_HELD_CAP = 256;

/**
 * How many noted repository-event spans one seat keeps before dropping the
 * oldest.
 *
 * A bounded record only: a run that notes far past this many distinct events
 * forgets its oldest spans, which at worst lets an ancient replay note once
 * more rather than growing the list without limit.
 */
const NOTED_REPO_EVENTS_CAP = 256;

/**
 * How many take lifecycles one stale seat holds before dropping the oldest.
 *
 * **Whole lifecycles, not frames.** A take is coalesced to its transitions
 * and newest level, so four takes is a bounded list that keeps a take's
 * `dictate_started` with its tail; an eviction past the cap is reported once
 * per overflow episode.
 */
const HELD_TAKES_CAP = 4;

/**
 * How many non-record-backed moments one stale seat holds.
 *
 * **Rule 25: nothing the record does not rebuild is dropped.** The bound is
 * only what keeps a stale window that never gets its fresh record from
 * growing the list forever; the oldest entries go first.
 */
const HELD_MOMENTS_CAP = 256;

/**
 * The update variants the desktop shell's folded record rebuilds.
 *
 * **Mirrors `records::rebuilt_by_record` in `client/src-tauri/src/records.rs`**
 * (the Rust source of truth), which excludes only the page-only
 * `mcp_operation_error` among the fold arms. A frame naming one of these
 * needs no replay while a seat's record is stale, whatever its envelope
 * number: the fresh record already carries its effect, so the variant is
 * frozen by variant. Record-ignored variants and `voice_audio` are skipped
 * unconditionally (other listeners on the connection receive frames from the
 * connection fanout independently, so nothing is dropped for them); only
 * non-record-backed moments (`mcp_operation_error`) and unknown variants are
 * held for replay in `publish`.
 */
const RECORD_BACKED: ReadonlySet<string> = new Set([
  'machine_turn',
  'chat_appended',
  'connection_failed',
  'hook_observation',
  'context_usage_snapshot',
  'mcp_snapshot',
  'work_changed',
  'monitors_changed',
  'background_tasks_changed',
  'processes_changed',
  'slash_commands_changed',
  'subagents_changed',
  'subagent_cards_changed',
  'file_index_changed',
  'permission_request',
  'question_request',
  'slack_post_pending',
  'browser_hand_off_pending',
  'terminal_hand_off_pending',
  'document_hand_off_pending',
  'terminal_changed',
  'settings_write_pending',
  'vault_ask_pending',
  'prompt_queued',
  'prompt_lifecycle',
  'prompt_cancel_resolved',
  'pending_interaction_resolved',
  'slack_draft_resolved',
  'browser_hand_off_resolved',
  'terminal_hand_off_resolved',
  'document_hand_off_resolved',
  'settings_write_resolved',
  'vault_ask_resolved',
  'turn_complete',
  'turn_cancelled',
  'turn_error',
]);

/** Variants the record touches nothing for; replaying them onto it is a no-op. */
const RECORD_IGNORED: ReadonlySet<string> = new Set(IGNORED);

/** Whether any owed range overlaps `from..to`. */
function overlaps(ranges: Range[], from: number, to: number): boolean {
  return ranges.some((range) => range.from <= to && range.to >= from);
}

/** The parts of `from..to` no owed range already covers. */
function uncovered(ranges: Range[], from: number, to: number): Range[] {
  const fresh: Range[] = [];
  let at = from;
  for (const range of ranges) {
    if (range.to < at) continue;
    if (range.from > to) break;
    if (range.from > at) fresh.push({ from: at, to: range.from - 1 });
    at = Math.max(at, range.to + 1);
    if (at > to) return fresh;
  }
  if (at <= to) fresh.push({ from: at, to });
  return fresh;
}

/**
 * Put a repository mutation on the strip as it arrives.
 *
 * **The frame is the tree's event, not the conversation's** - the chat fold
 * draws no row for it, so this is where a reader still meets it. The record's
 * own re-read (the core's `repo_nudge`) moves the tree; the line says what
 * moved while the re-read lands, and clears itself.
 */
function noteRepositoryEvent(update: SessionUpdate, slot: SessionSlot): void {
  const [name, payload] = variantOf(update);
  if (name !== 'chat_appended') return;
  const msg = payload['msg'];
  if (msg === null || typeof msg !== 'object') return;
  const held = msg as {
    type?: unknown;
    subtype?: unknown;
    kind?: unknown;
    branch?: unknown;
    provider?: unknown;
    identifier?: unknown;
    action?: unknown;
    repo?: unknown;
  };
  if (held.type !== 'system') return;
  if (held.subtype === 'vcs_state_changed') {
    git.note(
      slot,
      vcsLine(
        typeof held.kind === 'string' ? held.kind : null,
        typeof held.branch === 'string' ? held.branch : null,
      ),
    );
    return;
  }
  if (held.subtype === 'code_change_published') {
    git.note(
      slot,
      changeLine(
        typeof held.provider === 'string' ? held.provider : null,
        typeof held.identifier === 'string' ? held.identifier : null,
        typeof held.action === 'string' ? held.action : null,
        typeof held.repo === 'string' ? held.repo : null,
      ),
    );
  }
}

/** Whether an update is a chat row carrying a repository event the strip notes. */
function isRepositoryEvent(update: SessionUpdate): boolean {
  const [name, payload] = variantOf(update);
  if (name !== 'chat_appended') return false;
  const msg = payload['msg'];
  if (msg === null || typeof msg !== 'object') return false;
  const held = msg as { type?: unknown; subtype?: unknown };
  if (held.type !== 'system') return false;
  return held.subtype === 'vcs_state_changed' || held.subtype === 'code_change_published';
}

/**
 * Note a numbered repository event once per span in the current run.
 *
 * `from..to` is the frame's span; an overlapping span is a duplicate and is
 * skipped without noting. Ordinary chat rows record nothing.
 */
function noteNumberedRepositoryEvent(
  seat: Seat,
  update: SessionUpdate,
  from: number,
  to: number,
  slot: SessionSlot,
): void {
  if (!isRepositoryEvent(update)) return;
  if (overlaps(seat.notedRepoEvents, from, to)) return;
  coverRanges(seat.notedRepoEvents, { from, to });
  while (seat.notedRepoEvents.length > NOTED_REPO_EVENTS_CAP) seat.notedRepoEvents.shift();
  noteRepositoryEvent(update, slot);
}

/**
 * Watch one seat.
 *
 * **The seat's record is the client's, and so is its subscription.** The first
 * page to show a seat opens its subscription - that answer is what fills its
 * history - and no visit gives it back: every later visit is handed what the
 * seat holds, and the frames never stopped. Only a session ending
 * ([`releaseSeat`]), the connection closing, and the server refusing the seat
 * release it.
 *
 * **The subscribe happens with the first reader**, not at this call: a caller
 * that takes the store and never subscribes opens nothing of its own, and a
 * seat whose page is the only reader is subscribed by that page's own first
 * read. The second opener is the role: a page that can answer raises a seat
 * held as an observer, and that raise is a subscribe whether or not any page
 * has subscribed the store yet.
 *
 * **A seat the server refused gives its subscription back, and stays.** A
 * refusal is an answer rather than a subscription ("a refused subscribe
 * leaves nothing to hear"), so the record is cleared and the next visit opens
 * the seat afresh - while the seat itself is kept, because a conversation
 * holding it must go on holding whatever the next visit finds.
 */
export function watchSession(
  connection: Connection,
  slot: SessionSlot,
  /**
   * Whether this page can ANSWER the prompts it draws.
   *
   * **It is not a client's preference, and getting it wrong loses a card
   * either way.** A client counted as answering with no surface to draw a
   * browser or terminal hand-off on is handed one nobody sees; a client that
   * HAS the surface while subscribing as an observer leans on whoever else
   * can answer. So the caller states what it has: the page says yes exactly
   * when its composer - the thing with the dock in it - is wired in.
   *
   * **The role belongs to the connection rather than to this seat**, so this
   * is a second statement of it rather than the first: the home's own
   * subscribe declares the same yes once for the whole client, and this one
   * covers a page that reaches a seat before that subscribe lands. Either
   * statement is enough, because the role only ever rises.
   *
   * **Tool asks do not wait on this.** Every update reaches every subscriber
   * whatever its role, and a permission, question or tool ask parks for the
   * person whoever is attached - a client that connects later reads it from
   * the seat's `pending_asks`. The role decides only whether a browser or
   * terminal hand-off may raise.
   */
  answering: boolean,
  /**
   * `review` holds the seat's reads as the review page's own for as long as
   * this page does: the first subscribe carries it, every later read re-issues
   * it (a reconnect, a replacement frame), and the page's own cleanup takes it
   * back with `clearReview`.
   */
  options?: { review?: boolean },
): { subscribe: Readable<SessionRead>['subscribe'] } {
  const subject: Subject = { session: slot };
  const key = subjectKey(subject);
  const visited = seats(connection);
  let seat = visited.get(key);
  const review = options?.review === true;

  if (seat === undefined) {
    seat = createSeat(visited, connection, subject, answering, review);
    visited.set(key, seat);
  } else if (review) {
    // **A review page opening a visited seat asks for its own read**, whose
    // base is checked now rather than when the seat was last read. The intent
    // is set before any ask below, so the ask carries it.
    seat.review = true;
    if (answering && !seat.answering) {
      seat.answering = true;
      seat.open();
    } else {
      seat.reread();
    }
  } else if (answering && !seat.answering) {
    // **The role only ever rises, and a page that can answer has to say so.**
    // A seat nothing has subscribed yet has no open to ride, so this IS its
    // open, under the stronger role. A seat already subscribed as an observer
    // is re-asked under that role, which is one subscribe: what a page
    // mounting with a dock would have sent for itself.
    seat.answering = true;
    seat.open();
  }

  return { subscribe: seat.view.subscribe };
}

/** The seats held on one connection, made on first use. */
function seats(connection: Connection): Map<string, Seat> {
  const held = SEATS.get(connection);
  if (held !== undefined) return held;
  const fresh = new Map<string, Seat>();
  SEATS.set(connection, fresh);
  return fresh;
}

/**
 * Ask a visited seat for its record again, `review` for the review page's own
 * read: that read is the one that refreshes the branch diff's base first, so
 * a page opened hours after its seat's last read draws a diff whose base was
 * checked at the moment it was drawn.
 *
 * The intent is set on the seat, not spent on this one ask: a read that has
 * to wait for one in flight, a reconnect's own re-subscribe and a replacement
 * frame's read all carry it too. A seat never opened has nothing to ask
 * on; its first subscribe carries the intent instead.
 */
export function rereadSeat(
  connection: Connection,
  slot: SessionSlot,
  options?: { review?: boolean },
): void {
  const seat = seats(connection).get(subjectKey({ session: slot }));
  if (seat === undefined) return;
  if (options?.review !== undefined) seat.review = options.review;
  seat.reread(options);
}

/**
 * Let a seat's review read go, with no ask of its own: the page that held it
 * has gone, and the next ordinary read of that seat is an ordinary record.
 */
export function clearReview(connection: Connection, slot: SessionSlot): void {
  const subject: Subject = { session: slot };
  const seat = seats(connection).get(subjectKey(subject));
  if (seat === undefined) return;
  seat.review = false;
  // **The ask in flight was asked for the page that left.** Its answer stands
  // as an ordinary read: its diff is not installed and it is not marked as a
  // review read, so the scope goes with the page.
  seat.askingReview = false;
  // Nothing this page read belongs to a review sitting any more: a later
  // mount draws the held record without a base line until its own read lands.
  seat.readReview = false;
  seat.outran = false;
  // **A want latched behind that ask is no longer the review page's.** Left
  // at review scope, the answer landing would fire a fresh review read for a
  // page nobody draws.
  if (seat.wanted?.review === true) seat.wanted = { ...seat.wanted, review: false };
  // The held diff is the review page's own read: letting the seat go drops it
  // so a stale diff is not retained for the next ordinary page.
  if (seat.wire !== null && seat.wire.diff !== null) seat.wire = { ...seat.wire, diff: null };
  seat.paint();
  // **The transports learn it too.** Their held declaration is what a
  // reconnect re-asks with; left saying `review`, every reconnect would pay
  // a base fetch and a pinned scan for a seat nobody is reviewing.
  connection.declare(subject, { review: false });
}

/** Release a seat whose session has ended: no subscription outlives it. */
export function releaseSeat(connection: Connection, slot: SessionSlot): void {
  const held = SEATS.get(connection);
  const key = subjectKey({ session: slot });
  const seat = held?.get(key);
  if (held === undefined || seat === undefined) return;
  held.delete(key);
  seat.end();
}

/** One seat, opened: subscribed, listened to, and holding the record an update is applied to. */
function createSeat(
  visited: Map<string, Seat>,
  connection: Connection,
  subject: Subject,
  answering: boolean,
  review: boolean,
): Seat {
  const key = subjectKey(subject);
  // The seat this factory is for, for the asks that address one: every caller
  // builds it for a session subject.
  const held = seatOfSubject(subject);

  /**
   * A page is showing this seat: nothing is asked for it.
   *
   * **A read here would walk the record backwards.** It would re-derive the
   * record from the last snapshot the socket took, which is the record as it
   * was before every frame applied since; only a seat holding nothing reads,
   * and on a live connection that read is the subscription's own answer, in
   * flight already. The seat follows its frames from there.
   */
  function showing(): () => void {
    shown = true;
    // **A visited seat is subscribed once and stays subscribed** (the maintainer,
    // 2026-10-25): the first visit opens it, and leaving no longer gives it
    // back, so a return draws the record the frames kept current. Only a
    // session ending, the connection closing, and the server refusing the seat
    // release it.
    //
    // **The connection holds the answer, not the store.** A seat whose want it
    // no longer carries has a store all the same, so a return is the moment to
    // ask again (#3002): `holds` is the whole test, and only a transport that
    // really carries the want (a shell's string subject across its retry)
    // leaves it alone - a seat is the page's to re-open after a socket change.
    if (!connection.holds(subject)) open();
    if (seat.wire === null) read();
    return leaving;
  }

  /** This page has gone; the seat and its subscription stay. */
  function leaving(): void {
    shown = false;
    // Nothing draws the seat until a page returns, and a return draws its own
    // conversation, so the store keeps only what its readers fold.
    seat.held?.compact();
    // No frame paints for a page that has gone, so a record still waiting for
    // one is written now: it is what a return draws.
    if (queued !== null) flush();
    // **A refused seat gives its subscription back, and stays.** A refusal is
    // an answer rather than a subscription ("a refused subscribe leaves
    // nothing to hear"), so nothing is left to draw and the next visit opens
    // the seat afresh - while the seat itself is kept for that visit to find.
    // `release` gives back every reader and every server entry at once, so the
    // seat is left with no store and no wire subscription behind it.
    if (seat.held?.state().kind === 'refused') {
      connection.release(subject);
      seat.held = null;
      stopStore?.();
      stopStore = null;
      publish(null, null);
      return;
    }
  }

  /**
   * Release the seat because its session has ended: no subscription outlives
   * it.
   *
   * **A visited seat is given back by three doors**: its session ending
   * (here), the connection closing, and the server refusing the seat - which
   * releases this connection's hold while the seat itself stays. A page
   * leaving does not. `release`
   * gives back what the CONNECTION holds for the seat, not what this side
   * asked for: after a resume the server holds one where the page may hold
   * two readers, and a release that walked the readers would leave one
   * subscription, one work-watch hold and one store standing.
   */
  function end(): void {
    if (released) return;
    connection.release(subject);
    release();
  }

  const seat: Seat = {
    view: writable<SessionRead>(NOTHING, showing),
    wire: null,
    wireStale: false,
    unanchored: false,
    unanchoredSeen: 0,
    heldTakes: [],
    heldMoments: [],
    heldPatches: [],
    refused: null,
    held: null,
    answering,
    review,
    askingReview: false,
    readReview: false,
    outran: false,
    wanted: null,
    replaceFor: undefined,
    askingGeneration: null,
    askingAsk: null,
    asking: false,
    epoch: null,
    lastSeq: 0,
    seen: 0,
    generation: 0,
    marks: [],
    rangeAsks: new Map(),
    notedRepoEvents: [],
    owed: [],
    repairHeld: [],
    end,
    open,
    reread,
    paint: flush,
  };

  /**
   * The next arrival order for a take frame, moment or patch held for the
   * fresh record: takes and moments are held while the record is stale or
   * the seat is unanchored, patches only while the seat is unanchored (a
   * patch on a stale-only seat is dropped), and `publish` replays every held
   * kind (takes, moments and patches) in the order they arrived.
   */
  let holdOrder = 0;

  /**
   * Whether this stale episode already reported an overflow of held moments,
   * held takes or held patches. One report per kind per episode, reset by
   * `clearHeld`, so a long overflow cannot flood the console frame by frame.
   */
  let reportedMomentsOverflow = false;
  let reportedTakesOverflow = false;
  let reportedPatchesOverflow = false;

  /**
   * Whether the next published record should replay the takes, moments and
   * patches held while the seat was unanchored. Set when a same-epoch answer
   * anchors a refused seat without a run reset; `publish` consumes it.
   */
  let replayHeld = false;

  /**
   * The frame a publish is waiting for, or `null`.
   *
   * **Applying an update is immediate and only the redraw waits.** A frame is
   * folded the moment it arrives - the fold is cheap, and the record it leaves
   * is what the next fold reads - while the store is written once per painted
   * frame, carrying the record as it stands then. So a stream arriving faster
   * than the display refreshes costs one redraw per painted frame rather than
   * one per update: nothing dropped, the order kept, the held record exact
   * throughout.
   */
  let queued: number | null = null;

  /**
   * The paint's own deadline, armed while `queued` is: see the chat's twin
   * (`chat/conversation.ts`) - a callback the browser drops must cost one
   * throttled publish, not every later row.
   */
  let watchdog: ReturnType<typeof setTimeout> | null = null;

  /**
   * When the waiting publish was armed, by the wall clock - `0` when none is.
   *
   * The timer is a promise from the page that a suspended page can break, so
   * the wait keeps its own record: `soon` and `wake` read this rather than
   * trusting either callback to come.
   *
   * **The clock's one hole is a backward wall-clock step**, which under-counts
   * the interval and withholds the stamp heal until the clock re-advances or a
   * return fires. Accepted because `performance.now` freezes while the machine
   * sleeps, so a monotonic stamp would read near zero after a lid close -
   * exactly where the heal is needed.
   */
  let armedAt = 0;

  /**
   * Whether a page is showing the seat, which is when a frame is waited for.
   *
   * A seat the client holds and nobody is drawing has no paint to wait for, so
   * it is written at once rather than scheduling a callback per frame for a
   * store no reader hears - and the client holds every seat it has visited.
   */
  let shown = false;

  /**
   * The store facts no frame carries, as last drawn: a skipped version and a
   * patch this client could not place.
   *
   * **Only a change to one of these repaints.** The store also notifies for
   * every frame it retains for the chat's folder, and a repaint per frame is
   * what this page's paint throttle exists to avoid.
   */
  let drawnState = 'loading';
  let drawnHeld = 0;
  /** The listener on the held store's notifications: see `watchStore`. */
  let stopStore: (() => void) | null = null;

  /**
   * Write the record as it stands, with the refusal that goes with it, to the
   * store.
   *
   * A frame still waiting for its paint is dropped in the same breath: this
   * write states the record as it is NOW, and the paint would only state it
   * again.
   */
  function flush(): void {
    if (queued !== null) {
      cancelAnimationFrame(queued);
      queued = null;
    }
    if (watchdog !== null) {
      clearTimeout(watchdog);
      watchdog = null;
    }
    armedAt = 0;
    // **The store's own two facts ride every write.** `view.set` replaces the
    // value whole, so a write that named only the record dropped a held patch
    // and the catching-up state with it (rule 25).
    const store = seat.held;
    seat.view.set({
      wire: seat.wire,
      refused: seat.refused,
      review: seat.readReview,
      outran: seat.outran,
      heldPatches: store?.unexpected() ?? [],
      loading: store?.state().kind === 'loading',
      resyncing: store?.state().kind === 'resyncing',
    });
  }

  /**
   * Publish an applied update at the next painted frame, or at once when no
   * page is drawing the seat.
   *
   * The record has already moved by the time this is called: this is only the
   * redraw.
   */
  function soon(): void {
    // **Hidden is asked FIRST, ahead of the in-flight guard.** A frame armed
    // on a page that has gone hidden never fires - and a display going off
    // mid-turn is how a page usually gets there, so one is armed at the
    // instant it happens. Waiting would swallow this fold and every fold
    // after it, so the write goes out now; `flush` cancels the frame and its
    // deadline in the same breath.
    if (cannotPaint()) {
      flush();
      return;
    }
    if (queued !== null) {
      // **The deadline is the stamp, not the timer.** A suspended page can
      // lose both callbacks, and the guard would then swallow this update and
      // every update after it: one this far past the arming flushes what the
      // callbacks never did.
      if (Date.now() - armedAt >= PAINT_WATCHDOG_MS) flush();
      return;
    }
    if (!shown) {
      flush();
      return;
    }
    queued = requestAnimationFrame(flush);
    armedAt = Date.now();
    watchdog = setTimeout(flush, PAINT_WATCHDOG_MS);
  }

  /**
   * Whether an active refusal on a hidden page deferred its whole read to the
   * return. The return asks it on either transport: the shell's anchors and
   * catch-up may cover the seat, but a hide the shell's heartbeat never
   * observed gets no reconcile, so the page serves the deferred want itself.
   * A handoff, fresh answer or reset clears it earlier.
   */
  let deferredReread = false;

  /**
   * The page can paint again: draw what a suspended paint never did.
   *
   * **Recovery here must not depend on a new update or a read**, which is
   * what the armed callbacks failed to give - the window coming back is
   * itself the moment. Only a pending publish is drawn: with none, the
   * drawn record is already the held one, because every write either
   * published or armed, and nothing else clears that.
   */
  function wake(): void {
    // **The page's return is also the seat's re-ask.** A beat that stopped
    // because the page was hidden has nothing else to start it, so a seat
    // still refused - or one whose ask the connection never took - re-arms
    // here; a visible return says the same.
    if (
      typeof document !== 'undefined' &&
      !document.hidden &&
      (seat.held?.state().kind === 'refused' || !connection.holds(subject) || seat.unanchored)
    ) {
      retrySeat();
    }
    if (deferredReread && !cannotPaint()) {
      // **The deferred read is the page's, on both transports.** A hidden
      // active refusal deferred its whole read to the return; the shell's
      // anchors and catch-up may cover the seat, but a hide too brief for
      // the shell's heartbeat to observe gets no reconcile, so the return
      // serves the deferred want itself. A handoff, fresh replacement or
      // answer that landed first cleared `deferredReread` already.
      deferredReread = false;
      reread();
    }
    if (queued !== null) flush();
  }

  const visible = (): void => {
    if (!document.hidden) wake();
  };

  /**
   * The page's own returns, which ride the seat's lifetime.
   *
   * A suspended window loses the armed paint and can take its deadline with
   * it, so visibility returning, a bfcache restore and the window regaining
   * focus each draw the pending publish.
   *
   * **Registered for the seat and taken back with it.** A handler left on the
   * document closes over this seat and, through it, the connection it was made
   * on - and the shell replaces the connection when the address changes, so
   * one left behind pins that connection's whole store for the page's life
   * (#2136).
   */
  const pageReturns =
    typeof document !== 'undefined' && typeof window !== 'undefined'
      ? {
          listen(): void {
            document.addEventListener('visibilitychange', visible);
            window.addEventListener('pageshow', wake);
            window.addEventListener('focus', wake);
          },
          release(): void {
            document.removeEventListener('visibilitychange', visible);
            window.removeEventListener('pageshow', wake);
            window.removeEventListener('focus', wake);
          },
        }
      : null;

  /** Whether this seat's lifetime has ended: see `release`. */
  let released = false;

  /**
   * End the seat's lifetime.
   *
   * **A closed connection is gone for good** - nothing reopens one, and the
   * shell answers an address change with a new socket rather than with this
   * one - so the seat stops listening for the page and leaves the registry,
   * rather than waiting on a return that is never coming.
   */
  function release(): void {
    if (released) return;
    released = true;
    deferredReread = false;
    clearRetry();
    stopAsks?.();
    stopMessages?.();
    stopStatus?.();
    stopStore?.();
    stopAsks = null;
    stopMessages = null;
    stopStatus = null;
    stopStore = null;
    // **The seat's conversation goes with the seat**: its column's listeners
    // stop, so a same-slot successor's frames are not folded into a
    // conversation nothing draws. The rest of the connection's are kept.
    releaseConversation(connection, key);
    // A released seat's pending asks stay in the ledger as forgotten
    // tombstones, any supersede metadata cleared: a same-slot successor's ask
    // queues behind them, so the old answers retire their own tokens and are
    // dropped instead of pairing with the successor's ask or folding into it.
    abandonAsks(connection, key);
    // The answers its calls were opened with are the same conversation's.
    outputs.clear(key);
    clearHeld();
    clearAsking();
    seat.marks.length = 0;
    seat.rangeAsks.clear();
    seat.generation = 0;
    replayHeld = false;
    pageReturns?.release();
    visited.delete(key);
  }

  // A seat made on a connection that is already closed never hears the close
  // that would release it, so it takes no page listener at all.
  if (connection.status() !== 'closed') pageReturns?.listen();

  /** Drop the takes, moments and patches held for a previous occupant or run. */
  function clearHeld(): void {
    seat.heldTakes.length = 0;
    seat.heldMoments.length = 0;
    seat.heldPatches.length = 0;
    reportedMomentsOverflow = false;
    reportedTakesOverflow = false;
    reportedPatchesOverflow = false;
  }

  /**
   * The highest number this seat saw while an active refusal left it
   * unanchored, spending the tracker. `null` when the seat was not unanchored
   * or the answer names a different epoch - the frozen frames belonged to the
   * run the seat left.
   *
   * `nullKeepsEpoch` is true for tracked snapshots only: a tracked header
   * naming no occupant keeps the seat's epoch. It is false for handoff, fresh
   * replacement and catch_up snapshots and for seat anchors, each of which
   * naming no occupant starts its own null epoch.
   */
  function unanchoredOwed(epoch: string | null, nullKeepsEpoch: boolean): number | null {
    if (!seat.unanchored) return null;
    const highest = seat.unanchoredSeen;
    seat.unanchoredSeen = 0;
    if (epoch !== null) {
      if (epoch !== seat.epoch) return null;
    } else if (!nullKeepsEpoch && seat.epoch !== null) {
      return null;
    }
    return highest;
  }

  /**
   * Start a new run for the seat: bump the generation, clear the run's held,
   * owed, noted, range-ask and unanchored-stretch state, and reset the count
   * to the given baseline (never a high-water `Math.max`).
   *
   * **Marks stay**, now from an older generation, so an answer to an ask sent
   * before the reset is refused as pre-reset. A record of another occupant
   * is marked stale until the fresh record lands. `asking` and `wanted` stay
   * for the caller to decide the pending read wait.
   *
   * **Anchored by default.** An active `seat_range` refusal is the one
   * unanchored caller: it starts a new run with no baseline to trust, so the
   * seat holds its frames as unanchored until a fresh answer names one.
   */
  function resetRun(epoch: string | null, seq: number | null, anchored = true): void {
    seat.generation += 1;
    deferredReread = false;
    seat.owed.length = 0;
    seat.repairHeld.length = 0;
    seat.rangeAsks.clear();
    seat.notedRepoEvents.length = 0;
    clearHeld();
    replayHeld = false;
    seat.epoch = epoch;
    seat.unanchored = !anchored;
    seat.unanchoredSeen = 0;
    seat.lastSeq = seq === null ? 0 : seq - 1;
    seat.seen = seat.lastSeq;
    if (seat.wire !== null && seat.wire.header.session_id !== epoch) {
      seat.wireStale = true;
    }
  }

  /**
   * Take a record - and the refusal that goes with it - and write it at once.
   *
   * A read's answer is already everything the seat reads as, and a refusal is
   * the whole of it too: neither is a frame in a stream, so neither waits for
   * a paint.
   */
  function publish(next: SessionRecord | null, refused: string | null, outran = false): void {
    let record = next;
    if (record !== null) {
      // Only a fresh record clears the stale mark: a refusal or a patch
      // leaves the previous occupant's record in place. Cleared before the
      // replay so draw's stale guard never covers a held frame.
      const stale = seat.wireStale || replayHeld;
      seat.wireStale = false;
      replayHeld = false;
      if (stale) {
        // **The held takes and moments, and the patches held while the seat
        // was unanchored, replay onto the fresh record in arrival order
        // across all three kinds.** (Takes and moments are held while the
        // record is stale or the seat is unanchored; a patch is held only
        // while the seat is unanchored and is dropped on a stale-only seat.)
        // Each buffered frame carries one per-seat order, so a page-only
        // moment that arrived between two take frames replays between them,
        // while a repeated `dictate_level` still holds only the newest frame
        // of its take (tagged with that newest frame's arrival order). **Only
        // entries tagged with the fresh record's occupant replay**: a moment,
        // take or patch buffered for another epoch (or a reset run) is not
        // this record's to draw, so it is dropped with the rest.
        const epoch = record.header.session_id;
        type ReplayEntry =
          | { order: number; kind: 'take'; update: SessionUpdate }
          | { order: number; kind: 'moment'; update: SessionUpdate }
          | { order: number; kind: 'patch'; data: unknown };
        const replay: ReplayEntry[] = [];
        for (const take of seat.heldTakes) {
          if (take.epoch !== epoch) continue;
          for (const frame of take.frames) {
            replay.push({ order: frame.order, kind: 'take', update: frame.update });
          }
        }
        for (const moment of seat.heldMoments) {
          if (moment.epoch !== epoch) continue;
          replay.push({ order: moment.order, kind: 'moment', update: moment.update });
        }
        for (const patch of seat.heldPatches) {
          if (patch.epoch !== epoch) continue;
          replay.push({ order: patch.order, kind: 'patch', data: patch.data });
        }
        replay.sort((a, b) => a.order - b.order);
        for (const held of replay) {
          if (held.kind === 'take') {
            record = applyTake(record, held.update);
          } else if (held.kind === 'moment') {
            record = applyUpdate(record, held.update);
          } else {
            const patched = patchRecord(record, held.data);
            if (patched === null) {
              report('a seat patch carried no field this client draws', held.data);
            } else {
              record = withHeldTake(patched, record);
            }
          }
        }
        clearHeld();
      }
    }
    seat.wire = record;
    seat.refused = refused;
    // A refusal has no record for a read to have produced, so it is no
    // review answer either.
    seat.readReview = record !== null && seat.askingReview;
    seat.outran = record !== null && outran;
    flush();
  }

  /**
   * Take the record the seat is holding.
   *
   * **A read is the whole record and there is nothing else to take.** Every
   * slice a frame can carry has a handler, so an answer is not a refresh of a
   * few fields: it is the truth about the seat, and what a cold load, a
   * reconnect and a seat swap are owed.
   */
  function read(): void {
    if (seat.held === null) return;
    const state = seat.held.state();
    if (state.kind === 'refused') {
      // **A refusal the seat already holds is not news.** The beat below reads
      // the store on every retry, and publishing the same words again would
      // redraw every reader of the page for nothing.
      if (seat.wire !== null || seat.refused !== state.why) publish(null, state.why);
      // The refusal is the seat's state now, and nothing else will move it:
      // see `retrySeat`.
      retrySeat();
      return;
    }
    const data = seat.held.snapshot();
    if (data === null) return;
    const next = sessionFrom(data);
    // **A review page's diff belongs to the ask it answered.** An answer
    // landing after the page let the seat go carries no diff for a later
    // ordinary page, so only a review ask still in flight installs one.
    const answered = seat.askingReview ? next : { ...next, diff: null };
    publish(withHeldObservations(answered, seat.wire), null);
  }

  /**
   * Take an outrun answer's read-only slices, keeping the record the frames
   * carry.
   *
   * **Three slices have no frame of their own**: `reviews`, `tree_reviews`
   * and `resume_sessions` move by the server's seat patch like everything
   * else, but an ANSWER does not carry them as a delta - it is a whole
   * record, older than the frames it arrives beside. An answer the frames
   * outran is stale for what they carry, while its slices are the server's
   * own read of those stores; dropping it whole takes a review page's base
   * and a review notice's strip with it, so the drop keeps the frames'
   * record and takes the slices (#2563). **`diff` is not a patch field**: a
   * review-scoped answer supplies it, while an ordinary answer carries
   * `null` and must leave the review page's held diff standing.
   */
  function absorbReadOnly(): void {
    const data = seat.held?.snapshot();
    if (data === null || data === undefined || seat.wire === null) return;
    const answer = sessionFrom(data);
    publish(
      {
        ...seat.wire,
        // **Only a review ask still the page's takes its diff**: a late
        // outrun review answer after `clearReview` keeps the dropped diff out.
        diff: seat.askingReview ? (answer.diff ?? seat.wire.diff) : seat.wire.diff,
        reviews: answer.reviews,
        tree_reviews: answer.tree_reviews,
        resume_sessions: answer.resume_sessions,
      },
      null,
      true,
    );
  }

  /** Take the pending subscribe mark carrying `ask`, if one is there. */
  function takeMark(
    ask: number | undefined,
  ): { ask: number; generation: number; seen: number } | undefined {
    if (typeof ask !== 'number') return undefined;
    const at = seat.marks.findIndex((mark) => mark.ask === ask);
    if (at < 0) return undefined;
    const [mark] = seat.marks.splice(at, 1);
    return mark;
  }

  /** Whether a subscribe ask of the current run is still pending. */
  function pendingMarks(): boolean {
    return seat.marks.some((mark) => mark.generation === seat.generation);
  }

  /** Absorb a stale answer's read-only slices when its epoch matches the wire. */
  function absorbSameEpoch(epoch: string | null): void {
    if (!seat.wireStale && seat.wire !== null && seat.wire.header.session_id === epoch) {
      absorbReadOnly();
    }
  }

  /**
   * Take the answer in flight, then ask again for a read wanted while it was
   * on its way.
   *
   * The answer was encoded before that want, so it is taken for what it is
   * and the want is served by a second ask - never silently dropped, which
   * is how a page that asked during a seat's own open ended up drawing a
   * record it never asked for.
   */
  function answeredRead(): void {
    deferredReread = false;
    read();
    serveWanted();
  }

  /**
   * Ask for a read wanted while another was in flight.
   *
   * **Every path that spends an ask funnels through here**, including the one
   * that drops an answer the frames outran: a want left latched there would
   * be unserved with no ask outstanding - the two-sources answer this seat's
   * review read exists to prevent - and would fire later as a stray read.
   */
  function serveWanted(): void {
    const wanted = seat.wanted;
    if (wanted === null) return;
    seat.wanted = null;
    reread(wanted);
  }

  /** End the seat's asking wait, dropping the ask it tracked. */
  function clearAsking(): void {
    seat.asking = false;
    seat.askingAsk = null;
    seat.askingGeneration = null;
    seat.replaceFor = undefined;
  }

  /**
   * Ask the server for the record again.
   *
   * Nothing is asked while one ask is in flight - a full encode apiece, and a
   * second would queue behind the first - so a replacement wanted now is
   * recorded and asked for when the answer lands.
   *
   * **A seat with no subscription asks nothing, because there is nothing to
   * ask on.** A visited seat keeps its subscription, so this guard is reached
   * only by a seat never opened - and the first visit's own subscribe is its
   * ask. A held seat asks whether or not a page is drawing it: the frames
   * never stopped for it, so a reader that returns to a seat away from the
   * screen finds its record current rather than waiting on a read.
   */
  function reread(options?: { review?: boolean; replace?: string | null }): void {
    // **A read rides a subscription, so a seat the connection does not hold
    // asks nothing**: its store is not evidence (a refused or lost ask
    // answers one too), and the first subscribe is its read when one comes
    // (#3002). Asking on a subscription that is not there would spend a whole
    // encode on nobody's answer.
    if (!connection.holds(subject)) return;
    if (seat.asking) {
      // **A wanted read is recorded, not dropped**, and it keeps its own
      // scope: a whole encode is in flight and its answer was encoded before
      // this want, so it cannot serve it; the ask goes again when the answer
      // lands. Dropping it left a page that asked during a seat's own open
      // with a record it never asked for and no second ask coming.
      // **A review want outranks an ordinary one.** A want is served at its
      // stated scope, else the seat's own; either way the review read carries
      // the record a notice wants as well, and served as an ordinary read the
      // notice would spend the page's ask: an ordinary record, its base line
      // hidden, until the next move.
      const want = { ...(options ?? {}) };
      const prior = seat.wanted;
      const priorIsReview = prior !== null && (prior.review ?? seat.review);
      if (want.replace === undefined && prior?.replace !== undefined) {
        want.replace = prior.replace;
      }
      if (!(priorIsReview && want.review === false)) seat.wanted = want;
      return;
    }
    seat.asking = true;
    seat.askingAsk = null;
    // **What the ask is for**, so a burst of frames naming the same
    // replacement joins it rather than buying a second encode.
    seat.replaceFor = options?.replace;
    seat.askingGeneration = seat.generation;
    // **A one-shot scope, not the seat's.** A notice-driven read needs the
    // record and not a base refresh; the held intent is left as it is.
    const scope = options?.review ?? seat.review;
    seat.askingReview = scope;
    connection.refresh(subject, { review: scope, ask: 'reread' });
  }

  /** The beat a refused seat is asked again on, or `null` when none is armed. */
  let retry: ReturnType<typeof setTimeout> | null = null;

  /**
   * Ask a seat again, once a beat, while a page shows it and the connection
   * does not hold what the seat needs.
   *
   * **A seat is unheld in two ways.** Its subscription can be refused - an
   * answer rather than a subscription - and its ask can be lost before the
   * transport took it; the shell reports that loss in the frame a refusal
   * rides, and it is what arms this beat (#3002). **A refusal is
   * sometimes an answer and sometimes a wait**: a seat forge holds no session
   * for clears when it starts, and a copy behind a seal clears when the fold
   * applies it (#2514) - so the ask that comes back refused arms the next
   * beat, and the two continue until an answer lands.
   *
   * The re-ask differs by what stands behind the seat: a refused one has a
   * subscription, so a read goes out on it; an unheld one has none, so the
   * seat is opened. A refused seat whose read came back stale for the shell
   * is still unanchored, so the beat re-asks it on its own; streaming frames
   * never multiply the beat.
   */
  function retrySeat(): void {
    if (retry !== null || released) return;
    retry = setTimeout(() => {
      retry = null;
      if (released || !shown) return;
      // **A hidden page has no reader to redraw and no reason to ask.** The
      // beat stops here, and the page's own return re-arms it (`wake`).
      if (typeof document !== 'undefined' && document.hidden) return;
      // A dropped socket has nothing to ask on; the reconnect's own subscribe
      // is its ask, and a refusal it meets arms this beat again.
      if (connection.status() !== 'open') return;
      if (!connection.holds(subject)) {
        open();
        return;
      }
      if (seat.held?.state().kind === 'refused' || (seat.unanchored && !seat.asking)) {
        reread();
      }
    }, REFUSED_RETRY_MS);
  }

  /** The seat's lifetime has ended: nothing is owed a re-ask. */
  function clearRetry(): void {
    if (retry === null) return;
    clearTimeout(retry);
    retry = null;
  }

  /**
   * Listen to the held store for the two facts no frame carries.
   *
   * **A version gap and a patch the socket could not place live only in the
   * store**: `gap` and `unplaced` write nothing a page hears, and the whole
   * read a gap asks for clears both - so a seat that repainted only on frames
   * and answers held the patch and then dropped it without ever saying so
   * (rule 25). The reader repaints only when one of the two moves; every
   * other store change is a frame the chat's folder reads, and this record
   * must not be re-derived from it.
   */
  function watchStore(): void {
    stopStore?.();
    stopStore = null;
    const store = seat.held;
    if (store === null) return;
    stopStore = store.value.subscribe(() => {
      if (seat.held !== store) return;
      const state = store.state().kind;
      const count = store.unexpected().length;
      if (state === drawnState && count === drawnHeld) return;
      drawnState = state;
      drawnHeld = count;
      flush();
    });
  }

  /**
   * Open the seat's subscription - the first store, or the socket's half
   * again after a drop.
   *
   * **One subscribe, and it opens with the first reader** - a page showing
   * the seat, or a page that can answer arriving at one held as an observer.
   * Two subscribes are two whole records encoded and sent to a client that
   * keeps one copy (6.5 MB twice on a large seat, measured 2026-10-09).
   *
   * **A resume must not open a second store.** The first visit opened one and
   * the client still holds it; only the server's half died with the socket,
   * so the resume asks again through `relist`. An escalation to a stronger
   * role is a real second subscription and still goes through `subscribe`.
   */
  function open(): void {
    // **A seat the page already holds a store for is re-asked, not subscribed
    // again**, when the connection does not carry it: a relist opens no second
    // store and counts no second reader. The one case that is a real new
    // subscription is a page arriving with a stronger role on a seat already
    // held, which the server has never been asked for.
    const marksBefore = seat.marks.length;
    if (seat.held !== null && !connection.holds(subject)) {
      connection.relist(subject, { answering: seat.answering, review: seat.review });
    } else {
      seat.held = connection.subscribe(subject, {
        answering: seat.answering,
        review: seat.review,
        ask: 'open',
      });
    }
    // **No answer is coming for an ask the connection did not take**, so no
    // ask may wait on one: a latched ask would swallow the next wanted read.
    // The read gates on the same answer, so this is the only mirror of it.
    seat.asking = connection.holds(subject);
    seat.askingReview = seat.review;
    seat.replaceFor = undefined;
    seat.askingGeneration = seat.asking ? seat.generation : null;
    seat.askingAsk = null;
    if (seat.asking && seat.marks.length > marksBefore) {
      // The subscribe ask a synchronous transport reported on its way out.
      const mark = seat.marks[seat.marks.length - 1];
      if (mark !== undefined) seat.askingAsk = mark.ask;
    }
    watchStore();
  }

  /**
   * Listen to the seat: its frames, its refusals, and the socket's own life.
   *
   * Setup at the seat's creation rather than at its subscription: the seat
   * outlives any one subscription, and a listener that came and went with it
   * would drop the frames that crossed in the gap.
   *
   * **`release` unregisters them.** A released seat that kept listening would
   * pin its record and keep folding a same-slot successor's frames into a
   * seat nothing draws.
   */
  /**
   * Ask the seat for the frames between two numbers.
   *
   * **Silent, and never blocking.** The frames above the hole are held while
   * the answer is on its way, and the repaired stretch draws in sequence with
   * them - so a gap fills underneath the reader, in order, rather than the
   * reader watching a repaired row land below the frames that followed it. A
   * socket that is not open cannot ask, and nothing is kept for later: the
   * frames the reconnect's snapshot carries are the whole record, and the
   * numbers it stands at are where the reading resumes.
   */
  function askRange(from: number, to: number): boolean {
    if (to < from || held === null) return false;
    return connection.seatRange(held, seat.epoch, from, to);
  }

  /**
   * Book a stretch the record has seen but not applied, and ask for it once.
   *
   * **Each uncovered part is asked separately**, so a hole that grows at its
   * top asks only the new stretch, and a range already owed is not asked
   * again.
   */
  function owe(from: number, to: number): boolean {
    if (to < from) return true;
    const fresh = uncovered(seat.owed, from, to);
    coverRanges(seat.owed, { from, to });
    for (const range of fresh) {
      if (!askRange(range.from, range.to)) {
        // A socket that is not open cannot ask, so nothing is coming: the
        // held frames draw rather than waiting forever.
        releaseHeld();
        return false;
      }
    }
    return true;
  }

  /**
   * The whole-record answer carries every number below its encode point.
   *
   * **A hole below that point is filled by the record itself**, and a held
   * frame under it too: leaving them owed lets a repeat inside the stretch
   * draw a second time through the owed-range exception (#2564).
   */
  function acceptCarry(): void {
    fillRanges(seat.owed, 0, seat.lastSeq);
    seat.repairHeld = seat.repairHeld.filter((frame) => frame.seq + frame.span - 1 > seat.lastSeq);
  }

  /**
   * Draw every held frame, oldest first, and forget the owed ranges.
   *
   * The fallback for a socket that cannot ask: nothing is coming, and the
   * reconnect's snapshot is what answers the holes later.
   */
  function releaseHeld(): void {
    const waiting = seat.repairHeld.splice(0).sort((a, b) => a.seq - b.seq);
    seat.owed.length = 0;
    for (const frame of waiting) {
      seat.lastSeq = Math.max(seat.lastSeq, frame.seq + frame.span - 1);
      draw(frame.update, { seq: frame.seq, reach: frame.seq + frame.span - 1 });
    }
  }

  /**
   * Draw the frames that crossed the owed ranges, leaving the holes owed.
   *
   * **The hold cap must not swallow the hole it is waiting on** (#2564). A
   * held frame inside an owed range stands for numbers the record never
   * applied; drawing it here as though it had would make the late answer's
   * copy read as already drawn, and the row would vanish with nothing left to
   * ask for it. What crossed above the holes draws unordered; the holes
   * themselves wait for their answers.
   */
  function releaseHeldAbove(): void {
    const above: Seat['repairHeld'] = [];
    const inside: Seat['repairHeld'] = [];
    for (const frame of seat.repairHeld) {
      const reach = frame.seq + frame.span - 1;
      if (overlaps(seat.owed, frame.seq, reach)) inside.push(frame);
      else above.push(frame);
    }
    seat.repairHeld = inside;
    for (const frame of above.sort((a, b) => a.seq - b.seq)) {
      seat.lastSeq = Math.max(seat.lastSeq, frame.seq + frame.span - 1);
      draw(frame.update, { seq: frame.seq, reach: frame.seq + frame.span - 1 });
    }
  }

  /** Whether a drain is already running: one that re-enters its own loop returns. */
  let draining = false;

  /**
   * Draw the held frames whose numbers have become the drawn run's successors.
   *
   * **In sequence, or not at all.** A frame that jumps the run books its own
   * hole and waits (`owe`), so a second hole inside a held run is asked for
   * rather than stepped over - and a frame the record has already passed is
   * dropped, unless a hole still owes its numbers.
   */
  function drain(): void {
    if (draining) return;
    draining = true;
    try {
      for (;;) {
        seat.repairHeld = seat.repairHeld.filter(
          (frame) =>
            frame.seq + frame.span - 1 > seat.lastSeq ||
            overlaps(seat.owed, frame.seq, frame.seq + frame.span - 1),
        );
        const at = seat.lastSeq + 1;
        const index = seat.repairHeld.findIndex(
          (frame) => frame.seq <= at && at < frame.seq + frame.span,
        );
        if (index < 0) return;
        const [next] = seat.repairHeld.splice(index, 1);
        if (next === undefined) return;
        applyFrame(next);
      }
    } finally {
      draining = false;
    }
  }

  /**
   * Take an answer the frames have outrun, and ask for the numbers it does
   * not carry.
   *
   * **A stale answer is only taken when the record it answers is another
   * occupant's** (#2276), and then the stretch above its encode point is what
   * the frames had already carried into that record: one range ask reads it
   * back - the ring answers what it still holds, the transcript the rest - a
   * stretch rather than a whole server encode (#2563). The taken answer
   * stands for one range round trip, so a fact its frames carried since (a
   * settled turn) reads as its encode-point value until they land.
   */
  function takeOutrun(from: number): void {
    // The newest number the stream has shown, applied or held. Everything
    // above the answer's encode point is inside the range owed below.
    const above = seat.seen;
    seat.repairHeld.length = 0;
    seat.owed.length = 0;
    seat.lastSeq = from - 1;
    answeredRead();
    owe(from, above);
  }

  /**
   * Apply one frame's update to the record and publish it.
   *
   * Nothing reaches a seat whose first read has not landed: the read answers
   * the frames to come as well, and drawing before it would double every row
   * it carries. A numbered repository event is noted through the seat's
   * `notedRepoEvents` spans: a range overlapping one already noted in this
   * run is a duplicate and notes nothing, while ordinary chat rows record
   * nothing at all.
   */
  function draw(update: SessionUpdate, numbered?: { seq: number; reach: number }): void {
    if (seat.wire === null || seat.wireStale || seat.unanchored) return;
    if (held !== null) {
      if (numbered === undefined) {
        noteRepositoryEvent(update, held);
      } else {
        noteNumberedRepositoryEvent(seat, update, numbered.seq, numbered.reach, held);
      }
    }
    const next = applyUpdate(seat.wire, update);
    // An update this record has nothing to do with: publishing it would
    // redraw every reader of the page for no change at all.
    if (next === seat.wire) return;
    seat.wire = next;
    soon();
  }

  /**
   * One take frame, applied where it lands.
   *
   * **Not through the seat's sequence.** The family rides the connection's
   * `dictate` subject, which the server writes ahead of a seat's bulk, so the
   * frame is drawn on arrival: held for a seat gap it would wait out exactly
   * the delay the subject exists to remove, and its generation already says
   * whether it belongs to the live take.
   */
  function drawTake(update: SessionUpdate): void {
    if (seat.wire === null) return;
    if (seat.wireStale || seat.unanchored) {
      // **The record in hand is the previous occupant's.** The take is this
      // connection's own live state, so it waits for the fresh record rather
      // than drawing onto a record that is about to be replaced.
      holdTake(update);
      return;
    }
    const next = applyTake(seat.wire, update);
    if (next === seat.wire) return;
    seat.wire = next;
    soon();
  }

  /**
   * Hold one take frame for the fresh record, coalescing by take lifecycle.
   *
   * **A live take streams `dictate_level` at 20Hz**, so a raw frame FIFO
   * evicted `dictate_started` and replayed the tail onto a record with no
   * take to fold it onto. Frames group by generation (`apply.ts`'s
   * `ofThisTake`: an absent generation is the live take), repeated level
   * frames keep only the newest, and past the cap the oldest whole take
   * lifecycle goes, reported once per overflow episode with the seat's slot.
   * Every frame carries the seat's arrival order so `publish` replays it in
   * sequence with the held moments and patches.
   */
  function holdTake(update: SessionUpdate): void {
    const [name, payload] = variantOf(update);
    if (name === null) return;
    const order = holdOrder;
    holdOrder += 1;
    const generation = payload['generation'];
    let lifecycle: HeldTake | undefined;
    if (generation !== undefined) {
      for (let at = seat.heldTakes.length - 1; at >= 0; at -= 1) {
        const held = seat.heldTakes[at];
        if (held !== undefined && held.generation === generation && held.epoch === seat.epoch) {
          lifecycle = held;
          break;
        }
      }
    } else {
      const last = seat.heldTakes[seat.heldTakes.length - 1];
      lifecycle = last !== undefined && last.epoch === seat.epoch ? last : undefined;
    }
    if (lifecycle === undefined) {
      lifecycle = { epoch: seat.epoch, generation, frames: [] };
      seat.heldTakes.push(lifecycle);
      while (seat.heldTakes.length > HELD_TAKES_CAP) {
        seat.heldTakes.shift();
        if (!reportedTakesOverflow) {
          reportedTakesOverflow = true;
          report('a stale seat dropped held takes past the cap', {
            slot: held,
            cap: HELD_TAKES_CAP,
          });
        }
      }
    }
    if (name === 'dictate_level') {
      for (let at = lifecycle.frames.length - 1; at >= 0; at -= 1) {
        const frame = lifecycle.frames[at];
        if (frame !== undefined && variantOf(frame.update)[0] === 'dictate_level') {
          lifecycle.frames[at] = { order, update };
          return;
        }
      }
    }
    lifecycle.frames.push({ order, update });
  }

  /**
   * One frame of the seat's stream, live or repaired: the sequence decides.
   *
   * **Every numbered frame the workspace emits for a seat is numbered on that
   * seat's own counter** - the `Dictate*` take family and `VoiceAudio` cross
   * unsequenced - and the number is what says what the frame IS to this
   * record: the successor of what it holds applies, one ahead of it is a gap
   * to ask for, and one behind it is a frame already drawn - a replay, a
   * repeat, or a reorder, none of which is a hole. A frame that carries no
   * number throws nothing (a delivery the server forged for this connection
   * is drawn as the turn it reaches the model as, and stands in no sequence).
   */
  function applyFrame(frame: { seq?: unknown; span?: unknown; update: SessionUpdate }): void {
    const [name, payload] = variantOf(frame.update);

    // The three variants that REPLACE the record rather than patching it: a
    // seat waking up, connecting, or taking a new occupant. What they carry
    // is not a record - the seat's own session facts, and no transcript (the
    // wire empties it; a seat's history arrives as a page, never as an update
    // payload) - so the new occupant's state is owed one whole read.
    if (name !== null && REPLACES.includes(name)) {
      // **A live numbered seal restarts the count at 1**, whatever the
      // occupant id says: the server resets its counter for every
      // `Connected`/`SessionReplaced`, a same-occupant restart included, so
      // the epoch and counts move with it. `spawning` names no occupant and
      // resets nothing. A seq-less seal is one the desktop shell stripped
      // while parked - its anchor and records already hold where the stream
      // stands - so it passes through without resetting the run.
      const occupant = typeof payload['session_id'] === 'string' ? payload['session_id'] : null;
      if (name === 'session_replaced') {
        // The seat's own place settles here as well as in a live Chat's
        // `replaced`, so an evicted seat's saved place follows the occupant.
        places.settle(
          key,
          typeof payload['session_id'] === 'string' && payload['session_id'] !== ''
            ? payload['session_id']
            : null,
        );
        // An evicted seat has no Chat to run `replaced`'s `abandonAsks`: its
        // old occupant's asks are marked forgotten here, tombstones included,
        // with their metadata cleared. A live Chat owns the call so it runs
        // before the successor's ask goes out.
        if (!conversationsFor(connection).live.has(key)) abandonAsks(connection, key);
      }
      if ((name === 'connected' || name === 'session_replaced') && typeof frame.seq === 'number') {
        resetRun(occupant, 1);
      }
      // **One replacement is one read.** The shell holds the socket and folds
      // every seat's record, so it answers a replacement itself (`acted`) and
      // forwards the answer here as the ordinary snapshot frame; a read from
      // this page too spends a second whole encode of the same seat (measured
      // at 2-6 re-subscribes per swap). Where the page is the only reader -
      // the web - its own read is the one the replacement gets.
      if (connection.answersReplacements !== true) {
        // **A burst for one swap joins the read it started.** `spawning`
        // names no occupant and joins any replacement read in flight, so a
        // `spawning` then `connected` pair is one read; a frame naming an
        // occupant joins the read asked for that same one, and a different
        // occupant asks anew. **Only a read sent in the current generation
        // joins**: a numbered seal has reset the run past an in-flight read,
        // whose answer is pre-reset, so the new occupant owes its own read.
        const joined =
          seat.asking &&
          seat.askingGeneration === seat.generation &&
          seat.replaceFor !== undefined &&
          (seat.replaceFor === null || seat.replaceFor === occupant);
        if (!joined) reread({ replace: occupant });
      }
      return;
    }

    // **A stale wire freezes record-backed updates by variant, not by
    // number.** Anything the shell's folded record rebuilds cannot draw onto
    // the previous occupant's record, and advancing the sequence onto it
    // would make the fresh record look stale when it lands - the fresh record
    // carries it (a forged delivery-turn row with no number included).
    // Record-ignored variants and `voice_audio` are skipped unconditionally:
    // other listeners on the connection receive frames from the connection
    // fanout independently, so nothing is dropped for them. Only
    // non-record-backed moments (`mcp_operation_error`) and variants this
    // client does not know are held for replay in `publish` (rule 25).
    // A numbered frozen `chat_appended` carrying a repository event notes
    // the strip at most once per range, through the seat's `notedRepoEvents`
    // spans; ordinary chat rows record nothing. Replacement frames were
    // handled above.
    const seq = typeof frame.seq === 'number' ? frame.seq : null;
    const span = typeof frame.span === 'number' && frame.span > 0 ? frame.span : 1;
    if (seat.wireStale || seat.unanchored) {
      if (seat.unanchored && seq !== null) {
        seat.unanchoredSeen = Math.max(seat.unanchoredSeen, seq + span - 1);
      }
      if (name !== null && RECORD_BACKED.has(name)) {
        if (name === 'chat_appended' && held !== null) {
          if (seq === null) {
            noteRepositoryEvent(frame.update, held);
          } else {
            noteNumberedRepositoryEvent(seat, frame.update, seq, seq + span - 1, held);
          }
        }
        return;
      }
      if (name !== null && (name === 'voice_audio' || RECORD_IGNORED.has(name))) {
        return;
      }
      seat.heldMoments.push({ epoch: seat.epoch, order: holdOrder, update: frame.update });
      holdOrder += 1;
      if (seat.heldMoments.length > HELD_MOMENTS_CAP) {
        seat.heldMoments.shift();
        if (!reportedMomentsOverflow) {
          reportedMomentsOverflow = true;
          report('a stale seat dropped held moments past the cap', {
            slot: held,
            cap: HELD_MOMENTS_CAP,
          });
        }
      }
      return;
    }

    // **A machine turn's ending and a review's write are the record's to
    // state, and the server patches both.** The core's abort says only "not a
    // handoff": a CLI compaction running under the handoff is still running,
    // and only the record folds both sources - so the frame is not the answer
    // and the patch is. The `patch` arm below carries either of them in; no
    // read is asked for here.

    if (seq !== null) {
      // The frame stands for `span` of the seat's numbers - a run of token
      // appends crosses as the one frame they draw as - and it carries the
      // OLDEST of them.
      const reach = seq + span - 1;
      const seen = seat.seen;
      seat.seen = Math.max(seat.seen, reach);
      // A number this record already holds is already drawn: a repeat, a
      // replay, a reorder, or a repaired range below the drawn run - a stale
      // answer's rewound count can ask for numbers every reader has. One
      // inside an owed range is the exception: a hold-cap release can carry
      // `lastSeq` past frames that were never drawn (#2564).
      if (reach <= seat.lastSeq && !overlaps(seat.owed, seq, reach)) return;
      // **A jump past everything seen leaves a hole**, even when this frame
      // itself waits above one already owed - the stretch between the newest
      // number seen and this frame's is numbers nobody delivered (#2564).
      if (seq > seen + 1 && !owe(seen + 1, seq - 1)) {
        // Nothing is coming, so nothing waits: this frame draws unordered,
        // the fallback a closed socket has always had.
        seat.lastSeq = Math.max(seat.lastSeq, reach);
        draw(frame.update, { seq, reach });
        drain();
        return;
      }
      // **Everything above a hole waits.** Drawn at once, a repaired user row
      // would land below the assistant frames that streamed past it and open
      // a turn of its own at the foot; held, it draws in sequence once its
      // numbers are the run's successors.
      if (seq > seat.lastSeq + 1) {
        seat.repairHeld.push({ seq, span, update: frame.update });
        if (seat.repairHeld.length >= REPAIR_HELD_CAP) {
          // What crossed the holes draws; the holes themselves stay owed.
          releaseHeldAbove();
          // A hold that is all hole is still released rather than growing
          // without bound - the fallback the cap has always been.
          if (seat.repairHeld.length >= REPAIR_HELD_CAP) releaseHeld();
        }
        return;
      }
      seat.lastSeq = Math.max(seat.lastSeq, reach);
      fillRanges(seat.owed, seq, reach);
      draw(frame.update, { seq, reach });
      drain();
      return;
    }

    draw(frame.update);
  }

  /**
   * The epoch and the stream's reach, off the whole-read answer that carries
   * them.
   *
   * `seq` is the number the seat's next frame will bear, so the newest number
   * the answer covers is one less. Both are `null` from a server older than
   * the fields, which leaves the record's rule to the frames alone.
   */
  function reachOf(data: unknown): { epoch: string | null; seq: number | null } {
    const header = (data as { header?: { session_id?: unknown; seq?: unknown } } | null)?.header;
    return {
      epoch: typeof header?.session_id === 'string' ? header.session_id : null,
      seq: typeof header?.seq === 'number' ? header.seq : null,
    };
  }

  /** The listeners this seat installed, unbound when it is released. */
  let stopAsks: (() => void) | null = null;
  let stopMessages: (() => void) | null = null;
  let stopStatus: (() => void) | null = null;

  function watch(): void {
    const source = connection as Connection & Partial<AskSource>;
    stopAsks =
      source.onAsk?.((event) => {
        if (
          held === null ||
          event.seat.org !== held.org ||
          event.seat.project !== held.project ||
          event.seat.label !== held.label
        ) {
          return;
        }
        if (event.state === 'sent') {
          if (event.kind === 'subscribe') {
            seat.marks.push({ ask: event.ask, generation: seat.generation, seen: seat.seen });
            // **A renewal ask carries the asking wait.** The read bound
            // re-asks a loading seat with a replacement subscribe ask while
            // the first is still out; the wait belongs to the newest ask
            // sent, so the newest ask's answer ends the wait, a superseded
            // ask's release leaves the wait on the renewal, and the
            // renewal's own loss ends it.
            if (seat.asking) seat.askingAsk = event.ask;
          } else {
            seat.rangeAsks.set(event.ask, seat.generation);
          }
          return;
        }
        // lost: the ask was cancelled or superseded before it was answered.
        const at = seat.marks.findIndex((mark) => mark.ask === event.ask);
        if (at >= 0) seat.marks.splice(at, 1);
        seat.rangeAsks.delete(event.ask);
        if (
          event.kind === 'subscribe' &&
          seat.asking &&
          (seat.askingAsk === event.ask || !pendingMarks())
        ) {
          // The ask the asking wait tracked is gone (or no current-generation
          // mark remains for a wait whose tracked ask outlived a reset), so
          // no answer is coming for it; a latched want is served rather than
          // staying behind it, with pre-reset marks from an earlier run not
          // counted as pending.
          clearAsking();
          if (!pendingMarks()) serveWanted();
        }
      }) ?? null;
    stopMessages = connection.onMessage((message) => {
      if (message.kind === 'seat_anchors') {
        for (const anchor of message.seats) {
          if (
            held === null ||
            anchor.slot.org !== held.org ||
            anchor.slot.project !== held.project ||
            anchor.slot.label !== held.label
          ) {
            continue;
          }
          // **The record carries the parked stretch.** The shell folded it;
          // a repair owed before the park answers a stream that has moved on.
          //
          // **`anchor.seq` is the shell record's `header.seq`**: the NEXT
          // number the seat's stream owes (one past the newest folded number),
          // not the last delivered one. `session_id: null` means the header
          // names no occupant yet; it is adopted as the epoch all the same.
          //
          // **Every anchor runs the shared run reset**: generation bump,
          // `owed`/`repairHeld`/`rangeAsks`/`notedRepoEvents` and held takes,
          // moments and patches cleared, `epoch`/`lastSeq`/`seen` set to the
          // anchor's baseline (never a high-water `Math.max`), and a record of
          // another occupant (`null` included) marked stale until the fresh
          // record lands. `asking` and `wanted` stay: a read in flight is
          // answered by the catch-up snapshot. A refused seat's frozen stretch
          // above the anchor's count is owed back when the anchor stays in its
          // epoch.
          const owed = unanchoredOwed(anchor.session_id, false);
          resetRun(anchor.session_id, anchor.seq);
          if (owed !== null && owed >= anchor.seq) owe(anchor.seq, owed);
          break;
        }
        return;
      }
      if (message.kind === 'error') {
        // **A refused subscribe is this seat's own answer only when the socket
        // says so.** The socket hangs a refusal on the ask it answers and
        // names that ask's subject on the frame; this client holds every seat
        // it has visited, so a store that happens to be refused from an
        // earlier ask is not evidence that this refusal is its own. Absent a
        // subject - an older frame off the wire - the store's state is the
        // only answer there is, which is the rule this branch grew from.
        //
        // **Only its own refusal spends the ask in flight.** A blanket clear
        // on any subscribe refusal tells the seat no ask is outstanding while
        // one is still coming, so a read wanted meanwhile goes out on top of
        // it - a second whole encode - instead of latching behind the answer.
        // Anything else - a refused command, a page that could not be read, a
        // frame the server did not know - leaves the ask standing too, and
        // with it whatever whole record is still wanted.
        if (message.what === 'subscribe') {
          const named = message.subject;
          const ours =
            named === undefined || (typeof named !== 'string' && subjectKey(named) === key);
          if (ours && seat.held?.state().kind === 'refused') {
            clearAsking();
            // A refusal is the seat's own answer and a page draws why from it,
            // rather than keeping the record it read before the refusal.
            // A read wanted mid-flight is served by the refusal beat, which
            // asks again with the seat's own declaration.
            seat.wanted = null;
            read();
            return;
          }
          // **A subscribe the transport never took holds nothing, and the beat
          // is its re-ask.** No server answered this one, so the store is not
          // refused and the branch above cannot see it; without the beat the
          // seat stays blank for the connection's life (#3002). The ask that
          // goes is an open - a read has no subscription to ride.
          if (ours && !connection.holds(subject)) {
            clearAsking();
            retrySeat();
          }
          return;
        }
        // **A refused repair means read the seat again.** The numbers the
        // client holds came from a seat whose occupant has moved on: nothing
        // in this epoch can answer for them, and the whole record is what
        // tells it where the new one stands.
        if (message.what === 'seat_range' && message.seat != null) {
          if (subjectKey({ session: message.seat }) !== key) return;
          // **A refusal is active only for a range ask sent in this run.**
          // The entry is keyed by the wire ask id and generation; a refusal
          // answering an ask from before a reset is spent and ignored. An
          // active refusal is one of the run-reset events: it bumps the
          // generation (so every other in-flight range ask's refusal is
          // spent), clears the run's held, owed, noted and range-ask state,
          // returns the count to the baseline and buys one whole read.
          const ask = message.ask;
          const gen = typeof ask === 'number' ? seat.rangeAsks.get(ask) : undefined;
          if (typeof ask === 'number') seat.rangeAsks.delete(ask);
          if (typeof ask !== 'number' || gen !== seat.generation) return;
          resetRun(seat.epoch, null, false);
          if (cannotPaint()) {
            // **A hidden page has no paint to wait for and no reader to
            // redraw.** Keep the reset and defer the read to the page's
            // return, where `wake` serves it on either transport.
            deferredReread = true;
            return;
          }
          reread();
        }
        return;
      }
      if (message.kind === 'patch') {
        // **A seat's patch is a whole-field delta of what the frames cannot
        // carry** - the resolved machine state, the review rows. What moved
        // replaces that field, narrowed exactly as a read narrows it; the
        // frames keep every field the patch does not name. `diff` is not a
        // patch field: a review-scoped answer supplies it, an ordinary answer
        // carries `null` and leaves the held value while the review page
        // holds the seat.
        if (subjectKey(message.subject) !== key) return;
        // **A patch is the shell's fold for the fresh record.** While the
        // record in hand belongs to a previous occupant it is not the stale
        // record's to apply; the fresh record carries the patch. While the
        // seat is unanchored the patch is held for the anchoring record, like
        // takes and moments, rather than dropped in silence.
        if (seat.wireStale || seat.unanchored) {
          if (seat.unanchored) {
            seat.heldPatches.push({ epoch: seat.epoch, order: holdOrder, data: message.data });
            holdOrder += 1;
            if (seat.heldPatches.length > HELD_MOMENTS_CAP) {
              seat.heldPatches.shift();
              if (!reportedPatchesOverflow) {
                reportedPatchesOverflow = true;
                report('a stale seat dropped held patches past the cap', {
                  slot: held,
                  cap: HELD_MOMENTS_CAP,
                });
              }
            }
          }
          return;
        }
        if (seat.wire === null) {
          // **A patch before the seat's first read has no base to apply to**,
          // and it can be the ONLY delivery of a landing: the take's own
          // frames reach the connection that dictated, which a reconnected or
          // rebuilt page no longer is. The answer the read in flight brings
          // was encoded before this patch, so the seat asks for one more whole
          // read - the lost-data door rule 32 keeps for exactly a frame the
          // client cannot place.
          reread();
          return;
        }
        const patched = patchRecord(seat.wire, message.data);
        if (patched === null) {
          report('a seat patch carried no field this client draws', message.data);
          return;
        }
        // **A patch carries no take, and this connection's own must survive
        // it**: the same rule a whole-record answer keeps (#1880). A landing
        // marks its seat on the server (`mark_patches`), which sends this
        // patch with the composer's carried notice, and it can arrive beside
        // the reader's next take on the same seat - clearing the row there
        // would empty a recording that is still live.
        seat.wire = withHeldTake(patched, seat.wire);
        // A delta is painted like a frame, not flushed like an answer: this
        // is not a new read of the seat.
        soon();
        return;
      }
      if (message.kind === 'snapshot') {
        // By KEY rather than by the subject: a seat's subject is an object, and
        // the one the server answers with is a different object saying the same
        // thing, so `===` never matches it.
        if (subjectKey(message.subject) !== key) return;
        const reach = reachOf(message.data);
        const prov = message.provenance;
        // **The shell names what a snapshot is.** A handoff is the folded
        // record handed over; a fresh replacement/catch_up is the shell's own
        // current read. Both reset the run and end any pending read wait, and
        // owe back a refused seat's frozen stretch above the answer's count
        // when the answer stays in the seat's epoch. A stale shell answer
        // leaves the run alone and absorbs only the four read-only slices when
        // same-epoch and not stale-wired.
        if (prov?.kind === 'handoff') {
          const owed = unanchoredOwed(reach.epoch, false);
          resetRun(reach.epoch, reach.seq);
          clearAsking();
          answeredRead();
          if (owed !== null && reach.seq !== null && owed >= reach.seq) owe(reach.seq, owed);
          return;
        }
        if (prov?.kind === 'replacement' || prov?.kind === 'catch_up') {
          if (prov.fresh === true) {
            const owed = unanchoredOwed(reach.epoch, false);
            resetRun(reach.epoch, reach.seq);
            clearAsking();
            answeredRead();
            if (owed !== null && reach.seq !== null && owed >= reach.seq) owe(reach.seq, owed);
            return;
          }
          // **A stale shell answer naming another occupant can be the swap a
          // dropped frame announced.** The `session_replaced` that would
          // have moved the seat can be lost to a ring overflow; the record
          // still holds the previous occupant while the anchor or seal has
          // already named the new one. The stale record is not adopted
          // across occupants, but when its epoch is the seat's live one (or
          // the seat holds no epoch to call it old) one fresh whole read is
          // armed so the new occupant's record lands. An answer naming any
          // other non-null occupant is one the seat has already left and
          // stays ignored.
          const heldEpoch = seat.wire?.header.session_id ?? null;
          const otherOccupant =
            reach.epoch !== null &&
            (seat.wire === null || seat.wireStale || heldEpoch !== reach.epoch);
          if (otherOccupant && (seat.epoch === null || reach.epoch === seat.epoch)) {
            reread();
          }
          absorbSameEpoch(reach.epoch);
          // **A latched want waits for the in-flight page ask's answer.**
          // While a tracked ask of this generation is still out, serving the
          // want here would launch a second whole encode beside the answer
          // already on its way; the answer's own landing serves it.
          if (!seat.asking && !pendingMarks()) serveWanted();
          return;
        }
        // **A page answer the shell judged stale seeds nothing.** The shell
        // keeps its folded record and merges only the four read-only slices
        // into the store; adopting from the unseeded store would republish
        // the old record and revert drawn rows, and on a loading seat it
        // would advance the count for a record the store never received. It
        // still answers its ask: the mark is consumed, the asking wait is
        // retargeted or ended, a latched want is served, and a refused seat
        // stays unanchored, asking again on the beat rather than in a tight
        // loop.
        if (prov?.kind === 'page' && prov.fresh === false) {
          const mark = takeMark(message.ask);
          const preReset = mark !== undefined && mark.generation !== seat.generation;
          if (mark === undefined) {
            if (seat.asking) {
              if (seat.askingAsk !== null) takeMark(seat.askingAsk);
              clearAsking();
            }
          } else {
            if (seat.asking && seat.askingAsk === mark.ask) clearAsking();
            if (!preReset && seat.asking) {
              const pending = seat.marks.filter((entry) => entry.generation === seat.generation);
              if (pending.length === 0) {
                clearAsking();
              } else if (!pending.some((entry) => entry.ask === seat.askingAsk)) {
                const newest = pending[pending.length - 1];
                if (newest !== undefined) seat.askingAsk = newest.ask;
              }
            }
          }
          // A seat with no run yet still learns its occupant for a hole a
          // later frame opens; the count itself is not advanced from an
          // answer the shell kept out of the store.
          if (seat.epoch === null && reach.epoch !== null) seat.epoch = reach.epoch;
          absorbSameEpoch(reach.epoch);
          if (!seat.unanchored) {
            if (!seat.asking && !pendingMarks()) serveWanted();
            return;
          }
          // **The refused seat stays unanchored** until a tracked fresh
          // answer anchors it. Its read is owed again, on the beat or at
          // once for a want already latched, never as a synchronous re-ask.
          if (!seat.asking && !pendingMarks()) {
            if (seat.wanted !== null) {
              serveWanted();
            } else {
              retrySeat();
            }
          }
          return;
        }
        // **The answer is matched to its ask by id.** A snapshot naming no
        // tracked ask and no provenance is a cancelled or duplicate answer:
        // ignored as stale.
        const mark = takeMark(message.ask);
        if (mark === undefined) {
          // **On a refused seat an untracked answer cannot judge the wait.**
          // Its tracked ask is still in flight, so the mark and the asking
          // wait stay for the answer that anchors the seat; with no
          // current-generation ask left the wait ends and the refused seat's
          // read is served or re-armed on the beat, never as a synchronous
          // re-ask.
          if (seat.unanchored) {
            absorbSameEpoch(reach.epoch);
            if (!pendingMarks()) {
              if (seat.asking) clearAsking();
              if (seat.wanted !== null) {
                serveWanted();
              } else if (!seat.asking) {
                retrySeat();
              }
            }
            return;
          }
          // **The answer names no tracked ask**: it is a cancelled or raced
          // snapshot rather than the seat's own asking ask, so it is not
          // adopted - but any asking wait is ended with it (its tracked mark
          // is dropped too), so a latched want is served rather than stuck
          // behind a wait whose answer cannot be attributed. This runs for
          // any snapshot with no tracked mark, including one racing a
          // cancelled ask.
          if (seat.asking) {
            if (seat.askingAsk !== null) takeMark(seat.askingAsk);
            clearAsking();
          }
          absorbSameEpoch(reach.epoch);
          // **Any other current-generation ask still gates the latched want**:
          // serving it now would send a second whole encode beside the answer
          // still on its way, which serves it when it lands.
          if (!seat.asking && !pendingMarks()) serveWanted();
          return;
        }
        const preReset = mark.generation !== seat.generation;
        // **Only the ask the wait belongs to ends it.** An older ask's answer
        // landing mid-flight is pre-reset for the run but still leaves the
        // newer ask outstanding and any latched want waiting for that one.
        // A current-generation answer for the tracked ask ends the wait (the
        // renewal that superseded an earlier ask carries it); an answer for a
        // superseded ask keeps it, retargeted to the newest current-generation
        // ask still pending, or ends it when none remains.
        if (seat.asking && seat.askingAsk === mark.ask) clearAsking();
        if (!preReset && seat.asking) {
          const pending = seat.marks.filter((entry) => entry.generation === seat.generation);
          if (pending.length === 0) {
            clearAsking();
          } else if (!pending.some((entry) => entry.ask === seat.askingAsk)) {
            const newest = pending[pending.length - 1];
            if (newest !== undefined) seat.askingAsk = newest.ask;
          }
        }
        if (preReset) {
          // A pre-reset ask cannot judge this run: never adopted, read-only
          // slices absorbed when safe, a latched want served.
          absorbSameEpoch(reach.epoch);
          serveWanted();
          return;
        }
        // Current generation: the answer judges the run.
        // **Only a different non-null occupant is a wipe**: a header naming no
        // occupant keeps the epoch the seat holds, matching the gate's rule.
        if (reach.epoch !== null && reach.epoch !== seat.epoch) {
          // **An occupant change is a wipe, not a merge.** A `/new` or a
          // `/resume` starts the seat's count again at 1, so a frame this
          // record holds numbers belongs to a stream that is gone - and the
          // answer is read afresh rather than merged with it.
          const previous = seat.epoch;
          const next = reach.epoch;
          // **A first identification is not an occupant change.** A fresh
          // connection learns the seat's id on its first snapshot (`null -> id`);
          // settling there would drop a place recorded before any id was known
          // on a plain reconnect. Only a move between two known occupants
          // settles, and a snapshot naming no id leaves the place alone for a
          // later real replacement to settle.
          if (previous !== null && next !== previous) {
            // An epoch move is an occupant change for an evicted seat too - no
            // Chat is drawing it to run `Places.settle` itself, and no Chat
            // owns the old occupant's asks.
            places.settle(key, next);
            if (!conversationsFor(connection).live.has(key)) abandonAsks(connection, key);
          }
          resetRun(next, reach.seq);
          answeredRead();
          return;
        }
        if (reach.seq !== null && reach.seq - 1 < seat.lastSeq) {
          const moved = seat.seen !== mark.seen;
          if (moved) {
            // **With no record yet, there is nothing the frames carried
            // forward.** The answer is the first record the seat can draw, so
            // it is adopted rather than judged an outrun of a record that
            // does not exist - and the frames that outran it were never drawn
            // (there was no record to draw onto), so the stretch above its
            // encode point is asked back the way a swap's outrun stretch is.
            if (seat.wire === null) {
              const above = seat.seen;
              seat.repairHeld.length = 0;
              seat.owed.length = 0;
              seat.lastSeq = reach.seq - 1;
              answeredRead();
              owe(reach.seq, above);
              return;
            }
            // **An answer the frames have outrun is not taken.** The record
            // the frames carried forward IS the record for everything a frame
            // carries; its live-patched slices and, while a review ask is the
            // page's own, its diff are taken anyway (#2563). A swap's answer
            // for another occupant is taken through `takeOutrun` (#2276).
            if (seat.wire.header.session_id === reach.epoch) {
              absorbReadOnly();
            } else {
              takeOutrun(reach.seq);
            }
            serveWanted();
            return;
          }
          // **With no frame since the ask, a lowering answer is a server
          // restart**: the same occupant counts from 1 again, so it resets
          // the whole run rather than rewinding a high-water mark.
          resetRun(reach.epoch, reach.seq);
          answeredRead();
          return;
        }
        if (reach.seq !== null) {
          seat.lastSeq = reach.seq - 1;
          seat.seen = Math.max(seat.seen, seat.lastSeq);
          acceptCarry();
        }
        // **The answer anchors the seat**: a refused seat sequences again
        // from the count this answer names, the numbered frames frozen above
        // that encode point are owed back, and the takes, moments and patches
        // held while it was unanchored replay onto the fresh record.
        const wasUnanchored = seat.unanchored;
        const highest = unanchoredOwed(reach.epoch, true);
        seat.unanchored = false;
        if (wasUnanchored) replayHeld = true;
        answeredRead();
        if (highest !== null && reach.seq !== null && highest >= reach.seq) {
          owe(reach.seq, highest);
        }
        return;
      }
      // A repaired stretch, in answer to a range ask this seat made or to one
      // the ordering gate did: the frames fold through the SAME path a live
      // frame does - the sequence decides where each one lands - so a gap
      // fills underneath the reader rather than arriving as a second kind of
      // drawing, and a range nobody here asked for lands the same way.
      if (message.kind === 'seat_frames') {
        if (subjectKey({ session: message.slot }) !== key) return;
        if (typeof message.ask === 'number') seat.rangeAsks.delete(message.ask);
        for (const frame of message.frames) applyFrame(frame);
        return;
      }
      if (message.kind !== 'update') return;
      // **The connection is not this seat's alone.** The shell holds the home
      // for its whole life, and the server filters per CONNECTION over the
      // union of the subjects watched, so every other seat's frames arrive
      // here too. This is the server's own covering rule for a session - a
      // seat hears an update when the update's slot is that seat - and
      // without it a busy fleet would write another seat's frames into this
      // page's record.
      const at = slotOf(message.update);
      if (at === null || subjectKey({ session: at }) !== key) return;
      // **A take's frames ride the connection's dictate subject, not this
      // seat's.** They are unnumbered on the seat's counter, so the gate
      // passes them straight through, and they apply on arrival rather than
      // through the seat's sequence, where a gap would park them.
      if (isTakeUpdate(message.update)) {
        drawTake(message.update);
        return;
      }
      applyFrame(message);
    });
    // A drop takes any read in flight with it, and the reconnect answers with a
    // snapshot of its own - so the pacing must not stay stuck waiting on an
    // answer that died. The seat keeps this listener, so a drop while nobody is
    // showing the seat still leaves the reconnect's snapshot answered as the
    // whole record it is.
    stopStatus = connection.onStatus((next: ConnectionStatus) => {
      if (next === 'closed') {
        // **The seat's lifetime ends where its connection's does.** A drop
        // leaves the same connection reconnecting and this seat drawing what
        // it holds, so only a close - the shell replacing the socket on an
        // address change - releases it.
        release();
        return;
      }
      if (next !== 'open') {
        // **This branch is safe only because a non-open status is a REAL
        // socket change.** The web's own socket close sends `connecting`, and
        // the desktop's shell sends the pair when its socket generation
        // rises; nothing else can reach here on a live wire. Dropping the ask
        // and clearing the take on a socket that never went would leave a turn
        // unheard and a recording cut short.
        //
        // The ask in flight went with the drop, and the record this seat holds
        // is from before it: the answer the reconnect brings is the whole
        // record, so one is wanted.
        clearAsking();
        // **Every ask still outstanding on the dead socket is gone**, not
        // only the one `asking` tracked: no answer can arrive for their marks
        // or range-ask entries, so they are dropped with the socket. Mirrors
        // the transports' own ask-lost sweep on a drop.
        seat.marks.length = 0;
        seat.rangeAsks.clear();
        // **The run is unknown while the socket is down.** A reconnect's
        // seat answer can beat the home answer that names the new run, and a
        // stored proof must not be compared against the run it left.
        forgetRun();
        // The take's ROW goes with the socket: a still-capturing take is
        // dropped by the core, and a submitted one's transcript stays the
        // seat's to re-hand while the row this connection drew is over.
        // Left standing, the record draws a recording that is over (#1880).
        if (seat.wire !== null && seat.wire.composer.take !== null) {
          seat.wire = { ...seat.wire, composer: { ...seat.wire.composer, take: null } };
          soon();
        }
        return;
      }
      // **The socket re-asks the subjects it holds, and this seat's own
      // re-attach is below**, so a beat armed across the drop would be a
      // second ask behind them. The attach below is the one that answers -
      // and a refusal it meets arms the beat again.
      clearRetry();
      // **Only the seat on screen comes back live.** The rest stay stale and
      // re-attach on their next click, which is the resume rule; the shown
      // seat's own answer is the whole record. **A seat the connection still
      // holds is left alone** - a watch the shell never got to carry is its
      // own re-ask at `client_connect` - and one it does not hold is reopened
      // here, which is the page's own door (#3002).
      if (shown && !connection.holds(subject)) open();
    });
  }

  watch();
  return seat;
}

/**
 * A whole-record answer carries neither of the two things this view watched
 * for itself, and neither may go with it.
 *
 * **The take** is drawn off the record, so a replace that dropped the take
 * this connection's own updates had drawn emptied the screen while the
 * recording stayed live (#1880). The take is this connection's, and the
 * socket leaving `open` is what ends that claim.
 *
 * **The ending** is one dim line where a prompt's card was. The read carries
 * the seat's own last ending, and **when it carries the field the read is
 * authoritative** - `null` included, which is how the server says the seat
 * has none after its occupant changed. Only a read that does not carry the
 * field at all (`undefined`) leaves the line this view watched leave in
 * place. A read whose queue has rows is a queue that moved on, and the
 * ending goes with the one it belonged to.
 *
 * The take is carried and its sibling NOTICE is not: a take is live state a
 * replace must not touch, while a notice is a moment - and only a take is
 * owed back to a reader who was away - so a refusal line landing just before
 * a snapshot is the one thing this can wipe.
 *
 * **The diff** is the review page's own read: only a review-scoped answer
 * carries one, so an ordinary whole answer (`diff: null`) leaves the held
 * value standing while the review page holds the seat.
 */
function withHeldObservations(next: SessionRecord, previous: SessionRecord | null): SessionRecord {
  const ended =
    next.queue.length > 0
      ? null
      : next.queue_ended !== undefined
        ? next.queue_ended
        : (previous?.queue_ended ?? null);
  const held = withHeldTake(next, previous);
  const withDiff = { ...held, diff: next.diff ?? previous?.diff ?? null };
  if (withDiff.queue_ended === ended) return withDiff;
  return { ...withDiff, queue_ended: ended };
}

/**
 * The take this connection's own updates drew, kept over an answer that
 * carries none - the whole-record answer and the seat patch alike (#1880).
 */
function withHeldTake(next: SessionRecord, previous: SessionRecord | null): SessionRecord {
  const take = previous?.composer.take ?? null;
  if (take === null) return next;
  return { ...next, composer: { ...next.composer, take } };
}
