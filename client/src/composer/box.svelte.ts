/**
 * The state the box holds for one seat.
 *
 * The page hands the composer one record after another as the reader moves
 * between seats and the composer itself stays mounted across that move, so
 * everything the reader's own doing leaves behind - their words, the landing
 * they have taken, the prompt they answered - has to be kept per seat rather
 * than per component. Otherwise a seat's record is read into a box that
 * belongs to the seat the reader left: words already sent come back on the
 * next visit, and a draft one seat was typed on shows on another.
 *
 * A view holds the same state the same way, on its own session record rather
 * than on the app: each session owns its own input editor, its parked draft
 * and its post-take notice, so switching the active session swaps the editor
 * and nothing crosses between them.
 */

import { SvelteMap } from 'svelte/reactivity';

import { subjectKey } from '../protocol';
import type { DictateAxes } from '../session/wire';
import type { SessionSlot } from '../wire/types';
import { Landing } from './landing';
import {
  MAX_IMAGES,
  MAX_TOTAL_BASE64,
  base64Weight,
  nextPasteId,
  readPasted,
  type PasteFile,
  type PastedImage,
} from './paste';

/** The key one seat's box is held under, which is the subject the wire addresses it by. */
export function boxKey(slot: SessionSlot): string {
  return subjectKey({ session: slot });
}

/** The composer's own name on a take, shared by its landing memory and its
 *  dictation so the two ends cannot disagree. */
export const COMPOSER_SURFACE = 'composer' as const;

export class Box {
  /** The reader's own words, and the command a send named. A send still on its way is not here: it is the conversation's own row (`chat/echoes.svelte`). */
  draft = $state('');
  sent = $state<string | null>(null);
  /**
   * The dispatch id of a press the core answers itself, if the last press on
   * this seat was one. A refusal names that id and this box is where it lands;
   * a prompt that starts a turn posts an echo instead and leaves this null.
   */
  answeredDispatch: number | null = null;
  /** The prompt this box answered, while the core still lists it as waiting. */
  answered = $state<string | null>(null);
  /**
   * That prompt's own key, which is the id AND the question's index.
   *
   * A batch of questions rides one tool call, so the id alone would have the
   * dock stand down on the question AFTER the one the reader answered.
   */
  answeredKey = $state<string | null>(null);
  /**
   * The take whose words this box's answer carries, snapshotted at the press.
   *
   * **The identity, at the press, not the box's mark at the leave.** The words
   * are spent when the answered prompt leaves the record, and a landing that
   * arrives in between overwrites `dockTaken`/`feedbackTaken` - so the take
   * that must be spent is the one in the box when the reader answered. A
   * refusal keeps the prompt and the words standing, and an answer by a row
   * carried none.
   */
  answeredTake = $state<string | null>(null);
  refusal = $state<string | null>(null);
  /**
   * Why the last send from this box never left: the socket was not open, or
   * the transport refused the write.
   *
   * Held per seat like the words themselves, because the failure belongs to
   * the box it happened in - a line for one seat's lost send must not stand
   * over another seat's draft. The reader's next keystroke takes it away: the
   * words are still in the box, so once they type over them the line is about
   * a send they have already moved past.
   */
  sendLine = $state<{ tone: string; text: string } | null>(null);
  /**
   * The dispatch id of a press still crossing, or `null` when the box is not
   * waiting on one.
   *
   * **The words stay in the box until the crossing answers** (#3072), so the
   * send is still offered over them: a second Enter or click while this is
   * set is the same send being asked twice, and it is skipped rather than
   * dispatched under a second uuid. Not `$state`: nothing draws from it.
   */
  crossing: number | null = null;
  /**
   * Why the draft this box was drawing left the core without this reader
   * answering, drawn where the dock stood.
   *
   * The record drops the draft from `pending_asks` on the same update that
   * carries this, so the why has to be held here rather than read off the
   * draft that is gone.
   */
  ended = $state<{ tone: string; text: string } | null>(null);
  /**
   * The reader has moved in this box, which is what an ending line's life is
   * measured in: it shows once, and the first key, focus or seat change after
   * it takes it away.
   *
   * Here rather than beside each ending kind, because the lifetime is the
   * CLASS's rule: an ending added later must not have to remember to opt in.
   */
  moved(): void {
    this.ended = null;
  }
  /**
   * The line a capture the SERVER never saw left behind: a microphone that
   * would not open, or a take released with no connection to send it on.
   *
   * Held here rather than folded from the record, because the record has no
   * word for it - the failure happened before anything crossed - and it is
   * cleared when a take is attempted again rather than by the reader's typing
   * alone, so a retry does not start under a stale refusal.
   */
  dictateLine = $state<{ tone: string; text: string } | null>(null);
  /**
   * Whether [`dictateLine`] was written while the vault send-back box owned
   * the take, so the reset that clears the vault prompt takes its line with
   * it; a line the composer itself set must survive that reset. Not `$state`:
   * the drawn line is `dictateLine`, and nothing reads this mark.
   */
  vaultLine = false;
  /**
   * The held draft this box drew last, which is what tells a stand-down for
   * THIS draft from one for the next. Not `$state`: nothing draws from it.
   */
  shownDraft: string | null = null;
  /**
   * The held browser hand-off this box drew last, on [`shownDraft`]'s own
   * terms: what tells a stand-down for THIS hand-off from one for the next.
   */
  shownHandOff: string | null = null;
  /**
   * The held configuration write this box drew last, on [`shownDraft`]'s own
   * terms: what tells a stand-down for THIS write from one for the next.
   */
  shownWrite: string | null = null;
  /**
   * The held vault call this box drew last, on [`shownDraft`]'s own terms:
   * what tells a stand-down for THIS call from one for the next.
   */
  shownVault: string | null = null;
  /**
   * The held vault call this box sent an answer for, whether or not the
   * crossing was ever confirmed. It is what tells a late ending for the
   * reader's own timed-out answer from another view's answer.
   */
  attemptedVault: string | null = null;
  /** The line the reader's own typing has dismissed, which the next take clears. */
  dismissed = $state<string | null>(null);
  /**
   * The prompt this box's own words box belongs to, which is what tells its
   * words from the next prompt's.
   *
   * **Per seat, like the words themselves**: a parked hand-off keeps its line
   * across a visit to another seat, so the key has to survive that visit with
   * the words it keys.
   */
  askKey: string | null = null;
  /** What the reader wrote in the dock's or the bar's line. */
  dockDraft = $state('');
  /**
   * Whether the reader has swapped the ask's body for their own draft.
   *
   * The ask stays mounted and hidden rather than unmounted, because its
   * toggled set and marked row are its own state; the chip that swaps back is
   * on the live row, and the flag goes when the ask does.
   */
  draftOpen = $state(false);
  /** A take's words that landed in the dock, which is what brings its box the keyboard. */
  dockLanded = $state<string | null>(null);
  /** A landing the bar's line took, which the carry hands over if the line goes. */
  barLanded = $state<string | null>(null);
  /**
   * The ask whose bar prompt is still crossing, or `null`.
   *
   * **The send owns the line while this stands** (row d182ae95): the ask's
   * leave must not carry words the prompt has already taken into the chat's
   * draft, so the crossing clears the line on success and carries it on
   * failure - the one place that knows which happened. **The ask's own id,
   * not a flag**: a second bar send must not be released by the first one's
   * settle.
   */
  barSending = $state<string | null>(null);
  /**
   * The ask whose bar leave was deferred because its prompt was crossing, or
   * `null`: that crossing's settle runs the release, so a later prompt does
   * not carry a line the send owned. **The ask's id**: a superseded send's
   * settle must not move a line a newer send owns.
   */
  releaseOwed = $state<string | null>(null);
  /**
   * Words the bar's line was holding when it went away, in the chat's draft
   * now - what the parked hand-off's card says so they are not invisible.
   */
  carried = $state<string | null>(null);
  /**
   * When a landed take's words settled here: the whole of the beat's state.
   *
   * Read as a window rather than remembered as a flag a timer clears, so the
   * close cannot be lost with its timer.
   */
  beatAt = $state<number | null>(null);
  /** The draft the reader closed the list at, and which row a key would take. */
  closed = $state<string | null>(null);
  marked = $state(0);
  /**
   * The words this box's draft took, as the notice carried them: what its cut
   * row reads.
   *
   * **The take's own identity, not its words** (`noticeIdentity`): two takes
   * speaking the same text are two landings, and a text comparison would draw
   * the row for one whose words went elsewhere. `$state` and not a plain
   * field, because the row has to appear the moment the words land somewhere
   * this box re-renders from. The arm used to stand in for that memory and
   * drew the row on the bare press, which is the Cmd jerk (measured live,
   * 2026-10-15).
   */
  landed = $state<string | null>(null);
  /**
   * The take whose words the dock's box holds, by identity - the proof its
   * answer spends when the prompt resolves (row d182ae95).
   *
   * **The identity, not the words**: `sent` clears the seat's stored proof
   * only when it names this take, so a newer landing that arrived while the
   * dock waited keeps its own proof.
   */
  dockTaken = $state<string | null>(null);
  /** The take whose words the send-back box holds, by identity, on the same rule. */
  feedbackTaken = $state<string | null>(null);
  /**
   * This box's landing memory: the arm its own take's press set, the notice it
   * was set under, and the words this DRAFT took.
   *
   * One per box, which is one per seat: a take that outlives a visit elsewhere
   * still lands on the seat it began on. The rules live in `landing.ts`, where
   * the review and document pages keep the same memory; what is this box's own
   * is only which of its boxes the words went into.
   *
   * **The guard is load-bearing, not decorative.** Take news goes to the
   * connection that began the take, and the connection outlives a route
   * change: a take pressed on one surface keeps running after the reader
   * moves, and its notice reaches whatever surface is mounted then - this
   * box's arm is what keeps words this box never began out of its draft.
   */
  landing = new Landing(COMPOSER_SURFACE);
  /**
   * Which box a take's words belong to: `dock` for the dock's words row,
   * `composer` for the composer's own draft, `feedback` for Slack's send-back
   * box, `vault` for the vault send-back note, and `palette` for the open
   * command palette. **Stamped at the press (when the take starts)** from the
   * box the press named, else the open palette, the dock, the send-back note
   * holding the caret, or the composer draft, and **read through** for the
   * take's whole life - the row phase, the card and the landing all decide
   * from this one mark - so a prompt arriving or leaving mid-take cannot move
   * words that were spoken for the box the reader was in.
   *
   * `$state` so the palette's card and the field's phase follow the switch
   * the moment a take claims a box, before any record frame draws it.
   */
  tookFrom = $state<'dock' | 'composer' | 'feedback' | 'vault' | 'palette' | null>(null);
  /**
   * The send-back box's words, which the dock binds to its own field.
   *
   * Held here rather than in the dock because the landing effect writes into
   * it: a take begun in the send-back box lands its words in this field, and a
   * dock unmounted by a prompt answered mid-take would lose a draft it owned.
   */
  feedbackDraft = $state('');
  /**
   * Whether the send-back box is open, which is what makes it a landing target.
   *
   * A box closed before the words land falls back to the composer's draft: the
   * words are still the reader's, and a closed field has nowhere to put them.
   */
  feedbackOpen = $state(false);
  /**
   * A take's words that landed in the send-back box, which come with the
   * keyboard: the dock's own field focuses on the change.
   */
  feedbackLanded = $state<string | null>(null);
  /** The vault send-back box's words and open state, held like the held post's
   *  feedback box so a take begun there lands in its own note and an unmounted
   *  dock does not lose the draft. */
  vaultDraft = $state('');
  vaultOpen = $state(false);
  /** A take's words that landed in the vault note, which bring its caret back. */
  vaultLanded = $state<string | null>(null);
  /** The take whose words the vault note holds, by identity. */
  vaultTaken = $state<string | null>(null);
  /**
   * The dictation axes this seat was last set to, or `null` while it has not
   * been edited - which is what makes the config's own value the default.
   *
   * The value is remembered on this machine under the seat's key, so what is
   * held here is the current run's copy of it: a reload reads the stored one
   * back through `axesFor`.
   */
  axes = $state<DictateAxes | null>(null);
  /** The input this seat records from, or `null` for the system default. */
  device = $state<string | null>(null);
  /**
   * The images this box's draft carries, in the order they were pasted.
   *
   * Part of the draft, per seat like the words: a chip follows the seat it was
   * pasted into and never walks into the seat being moved to, and a send takes
   * the ready ones with it. **The list is replaced whole, never mutated in
   * place**, so a chip settling from `reading` to `ready` is one update.
   */
  attachments = $state<PastedImage[]>([]);
  /**
   * The line a paste the box refused left, where a chip could not carry it.
   *
   * One refusal has no chip to speak through - more images than one prompt
   * takes - so it says so in the notice row above the field. Per seat like the
   * words, because the paste happened in this box; typing over the draft
   * dismisses it the way every other notice goes.
   */
  pasteLine = $state<{ tone: string; text: string } | null>(null);
  /**
   * The last press whose frame crossed, and whether images rode it.
   *
   * A refusal that lands AFTER the crossing (the core refuses a prompt it
   * already accepted) is matched to the box by its dispatch id, and this is
   * what lets that box say the images went with the refusal. Not `$state`:
   * nothing draws from it, only the line it leads to does.
   */
  lastCarried: { dispatch: number; images: boolean } | null = null;

  /**
   * Take one pasted file into the draft.
   *
   * **The chip draws before the bytes land.** Reading is a promise off the
   * clipboard, and a paste that showed nothing until it resolved would read as
   * ignored; the chip says `reading` and settles into its thumbnail or its
   * named refusal. Every refusal is named on the chip - the server SKIPS an
   * image its validation refuses, so a paste that got through would vanish
   * from the prompt without a word.
   */
  async attach(file: PasteFile): Promise<void> {
    // The name every line about this paste uses, including the chip's.
    const name = file.name === '' ? 'pasted image' : file.name;
    // **Refusals are bounded too.** A refused chip stays for its reason, but
    // the draft keeps at most a prompt-worth of them, oldest first out;
    // otherwise a run of failed pastes grows the composer without limit.
    this.evictOldestRefusal();
    // **Only a chip that could ride takes a slot.** A refusal stays in the
    // list so its reason is drawn on it, but it never rides and must not
    // stand a valid paste off with a count it is not part of.
    const riding = this.attachments.filter((held) => held.state !== 'error').length;
    if (riding >= MAX_IMAGES) {
      this.pasteLine = {
        tone: 'bad',
        text: `Only ${String(MAX_IMAGES)} images fit in one prompt; ${name} was not added.`,
      };
      return;
    }
    const id = nextPasteId();
    this.attachments = [
      ...this.attachments,
      {
        id,
        name,
        mime: file.type,
        state: 'reading',
        data: null,
        thumb: null,
        bytes: null,
        reason: null,
      },
    ];
    const read = await readPasted(file);
    this.attachments = this.attachments.map((held) => {
      if (held.id !== id) return held;
      if (!read.ok) return { ...held, state: 'error', reason: read.reason };
      // The whole command has to fit the server's inbound message cap, not
      // only each image its own: the images that were ready before this one
      // plus this payload is what the send will carry.
      const carried = base64Weight(this.attachments.filter((image) => image.state === 'ready'));
      if (carried + read.data.length > MAX_TOTAL_BASE64) {
        // **The payload is kept on a weight refusal.** It fits the image and
        // the prompt may make room for it when another chip leaves, and a
        // refusal that could never be re-derived would force a re-paste.
        return {
          ...held,
          state: 'error',
          data: read.data,
          thumb: read.thumb,
          bytes: read.bytes,
          reason: 'The images together are past the 15 MB one prompt can carry.',
        };
      }
      return { ...held, state: 'ready', data: read.data, thumb: read.thumb, bytes: read.bytes };
    });
    // **The bound runs on the settle too, not only at the next paste.** One
    // clipboard gesture attaches several files synchronously, so their chips
    // are all `reading` when the attach-start bound looks; by the time they
    // settle, nothing else would trim the overflow.
    this.evictOldestRefusal();
    this.capRetainedPayloads();
  }

  /** Drop the oldest refusal past a prompt-worth of them. */
  private evictOldestRefusal(): void {
    const refused = this.attachments.filter((held) => held.state === 'error');
    if (refused.length <= MAX_IMAGES) return;
    const oldest = refused[0]?.id;
    if (oldest === undefined) return;
    this.attachments = this.attachments.filter((held) => held.id !== oldest);
  }

  /**
   * Keep the bytes a weight refusal holds for promotion under the bound the
   * prompt itself obeys.
   *
   * The payload is what lets a refused image be admitted when room frees, so
   * it is kept - but only up to the same 15 MB the riding images share, oldest
   * payload first out. A refusal whose payload goes keeps its chip and its
   * name; its reason turns past tense, because it is now pinned to the list it
   * was refused against and can never be re-admitted.
   */
  private capRetainedPayloads(): void {
    let retained = this.attachments.reduce(
      (sum, held) => sum + (held.state === 'error' ? (held.data?.length ?? 0) : 0),
      0,
    );
    if (retained <= MAX_TOTAL_BASE64) return;
    for (const held of this.attachments) {
      if (retained <= MAX_TOTAL_BASE64) break;
      if (held.state !== 'error' || held.data === null) continue;
      retained -= held.data.length;
      this.attachments = this.attachments.map((image) =>
        image.id === held.id
          ? {
              ...image,
              data: null,
              thumb: null,
              bytes: null,
              reason: 'Was past the 15 MB one prompt carries; paste it again once there is room.',
            }
          : image,
      );
    }
  }

  /** Take one image off the draft, by the id its chip was drawn under. */
  removeAttachment(id: string): void {
    this.attachments = this.attachments.filter((held) => held.id !== id);
    this.promoteWeightRefusals();
  }

  /**
   * Admit the weight refusals that fit now that the draft has shrunk.
   *
   * A chip refused for the 15 MB total keeps its payload, so removing another
   * image can make it valid; the verdict is re-derived here rather than read
   * once at settle, which would leave it refused against a list it no longer
   * belongs to.
   */
  private promoteWeightRefusals(): void {
    let carried = base64Weight(this.attachments.filter((held) => held.state === 'ready'));
    this.attachments = this.attachments.map((held) => {
      // Only a weight refusal kept its payload; a type or read refusal has
      // none and is never promoted.
      if (held.state !== 'error' || held.data === null) return held;
      if (carried + held.data.length > MAX_TOTAL_BASE64) return held;
      carried += held.data.length;
      return { ...held, state: 'ready', reason: null };
    });
  }

  /** The images a send carries, in the wire's own shape. */
  ridingAttachments(): { data: string; mime_type: string }[] {
    return this.attachments.flatMap((held) =>
      held.state === 'ready' && held.data !== null
        ? [{ data: held.data, mime_type: held.mime }]
        : [],
    );
  }

  /**
   * The draft's images leave once the prompt that carried them crossed.
   *
   * **By id, not wholesale**: the crossing is a round trip, and a chip pasted
   * while it was in flight belongs to the next prompt, not the one that just
   * went. The caller passes the ids the press saw.
   */
  clearAttachments(ids: readonly string[]): void {
    this.attachments = this.attachments.filter((held) => !ids.includes(held.id));
  }
}

/** The boxes one composer holds, one per seat, made the first time a seat is shown. */
export class Boxes {
  #held = new SvelteMap<string, Box>();

  /**
   * The box for a seat, which is the one it was handed before if it has been
   * shown already - a reader returning to a seat meets the words they left.
   */
  of(key: string): Box {
    const held = this.#held.get(key);
    if (held !== undefined) return held;
    const made = new Box();
    this.#held.set(key, made);
    return made;
  }

  /**
   * The box a seat already holds, or `undefined` for one nothing has drawn -
   * an update for such a seat has no dock behind it to explain, and minting a
   * box would keep its line for a page that never showed it.
   */
  held(key: string): Box | undefined {
    return this.#held.get(key);
  }

  /**
   * Drop every vault answered mark, whichever seat holds it.
   *
   * **The mark belongs to the connection, not only to the seat on screen.** A
   * reader can switch seats with a vault answer outstanding; the link then
   * drops while another seat is shown, and the re-listed ask would come back
   * marked answered with every verb inert. The mark's key names its kind, so
   * only vault marks are taken.
   */
  clearVaultAnswers(): void {
    for (const box of this.#held.values()) {
      if (box.answeredKey === null || !box.answeredKey.startsWith('vault:')) continue;
      box.answered = null;
      box.answeredKey = null;
    }
  }

  /** The box waiting on one core-answered press, by the dispatch id it minted. */
  answered(dispatch: number): Box | undefined {
    for (const box of this.#held.values()) {
      if (box.answeredDispatch === dispatch) return box;
    }
    return undefined;
  }

  /**
   * The box whose last crossed press a dispatch refusal names, when that
   * press carried images: the one that has to say they did not go.
   */
  carriedBy(dispatch: number): Box | undefined {
    for (const box of this.#held.values()) {
      if (box.lastCarried?.dispatch === dispatch && box.lastCarried.images) return box;
    }
    return undefined;
  }
}
