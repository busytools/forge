/**
 * The memory a page keeps of a seat's takes: the arm this page's own capture
 * set, and the words it has already placed.
 *
 * **A page places words only for takes it began.** The arm is set at the press
 * and spent by the notice it places, so a notice arriving with no arm behind
 * it - a page that attached or reloaded, or a take another connection began -
 * puts nothing in the reader's box. The arm is the SEAT's, as a page's boxes
 * are: a take that outlives a visit elsewhere still lands on the seat it began
 * on.
 *
 * **And the take names the surface it began on**, which is what keeps a LANDED
 * notice out of a surface that never began it: the seat holds the words until a
 * prompt sends them, so the record re-hands them (`carried`) to whatever page
 * reads next - and a review box's words must not arrive in the composer that
 * way. The arm covers a take this page watched; the surface covers the record's
 * own re-hand.
 *
 * Shared rather than one per page - the composer's own box holds one - because
 * the rules are the same on every surface that dictates: what a surface
 * differs in is only which of its boxes the words go into, and its own name in
 * the take.
 */

import type { Notice, Surface } from './wire';

/** The prefix every stored take shares, so a new server run can drop them all. */
const LAST_TAKE_PREFIX = 'forge.dictate.take.';

/** The server run the stored takes belong to. */
const BOOT_KEY = 'forge.dictate.boot';

/**
 * The generation of the last take this client dictated on a seat, kept in the
 * browser's own storage so a reload finds it. It is what tells a carried
 * notice this client's own from another client's on the same seat: the record
 * re-hands landed words to every reader of the seat, and without this a web
 * dictation lands in the desktop's composer as well.
 */
function lastTakeKey(seat: string): string {
  return `${LAST_TAKE_PREFIX}${seat}`;
}

/**
 * Remember which server run the stored takes belong to, dropping the ones a
 * previous run left.
 *
 * **A restart starts the take generations at 1 again**, while this browser's
 * storage survives - so a generation kept from the last run can match a fresh
 * take's number and let another client's carried words land here. A different
 * boot id is what tells the two runs apart; its takes cannot be compared with
 * the last one's, so they go before any comparison can happen.
 */
export function rememberBoot(bootId: string): void {
  try {
    const storage = globalThis.localStorage;
    if (storage === null || storage === undefined) return;
    if (storage.getItem(BOOT_KEY) === bootId) return;
    const stale: string[] = [];
    for (let index = 0; index < storage.length; index += 1) {
      const key = storage.key(index);
      if (key !== null && key.startsWith(LAST_TAKE_PREFIX)) stale.push(key);
    }
    for (const key of stale) storage.removeItem(key);
    storage.setItem(BOOT_KEY, bootId);
  } catch {
    // Storage refused; the guard fails closed on its own.
  }
}

function lastTake(seat: string): number | null {
  try {
    const raw = globalThis.localStorage?.getItem(lastTakeKey(seat));
    if (raw === null || raw === undefined) return null;
    const value = Number(raw);
    return Number.isFinite(value) ? value : null;
  } catch {
    // A refused read looks the same as "this client never dictated", so a
    // carried notice from this seat is refused. Say so rather than blaming
    // the other client for words of ours.
    console.warn('dictation: storage refused the read, so a carried take cannot be matched');
    return null;
  }
}

function keepTake(seat: string, generation: number): void {
  try {
    globalThis.localStorage?.setItem(lastTakeKey(seat), String(generation));
  } catch {
    // The arm guards this session, but a reload loses it: a refused write
    // means the words will not be placed back. Say so rather than dropping
    // them silently.
    console.warn('dictation: storage refused the take, so a reload cannot place its words');
  }
}

/**
 * What a notice IS, for a memory that has to tell one from another.
 *
 * The take's `generation` where the record carries it: two notices with the
 * same words are the same notice only when their takes are, which is what
 * tells a landing the record re-hands from a take that spoke the same words
 * again. **A record from a server older than the field falls back to kind and
 * text**, which cannot tell those two apart - accepted, and the reason the
 * number is carried wherever it crosses.
 */
export function noticeIdentity(notice: Notice): string {
  if (notice.generation !== undefined) return `take:${String(notice.generation)}`;
  return notice.kind === 'line' ? `line:${notice.tone}:${notice.text}` : `landed:${notice.text}`;
}

export class Landing {
  /** Which surface this memory belongs to: the name its own takes carry. */
  readonly #surface: Surface;
  #seat: string | null = null;
  /**
   * The seat this page's own capture began a take on, the notice it was set
   * under, and the take's own generation once the record shows it.
   *
   * **The generation is what ties a carried record re-hand to THIS take**: the
   * seat patch that carries the landed words replaces the whole composer, so
   * the take whose generation would prove the pairing is gone by the time the
   * notice arrives. Read off the record while the take is drawn, it is kept
   * here - and a re-hand whose generation differs is another take's words,
   * however much the surface matches.
   */
  #armed: { seat: string; under: string | null; generation: number | null } | null = null;
  /** The notice whose words this box took, by identity. */
  #placed: string | null = null;

  constructor(surface: Surface) {
    this.#surface = surface;
  }

  /**
   * This page's own capture has begun a take on `seat`: the arm its landing
   * waits on, and the notice the record was already showing when it did.
   *
   * **Set at the press rather than read off the record.** The record a page
   * reads is written once per painted frame (`session/live.ts`), so a take
   * whose start and end fold into one write arrives as a state with no take in
   * it at all - and a memory armed off the record then refuses the words the
   * reader spoke (the composer's own quick-release fix, the maintainer, 2026-10-15).
   *
   * `under` is the notice still on the record at the press - the previous
   * landing, re-read by any write before the take's own start clears it. The
   * landing skips it rather than consuming the arm on it: spending the arm
   * there left the new take's own words nowhere to go.
   */
  arm(seat: string, under: Notice | null): void {
    this.#armed = { seat, under: under === null ? null : noticeIdentity(under), generation: null };
  }

  /**
   * The take's own start frame named its `generation`: the arm keeps it, so a
   * carried re-hand can be proved this take's own even when the seat's record
   * never drew the take - a busy seat whose first whole read has not landed
   * drops the take frames, and a fresh install has no stored generation to
   * fall back on (#3193 review).
   *
   * **The record's own draws feed the same field** (`place`), so a surface
   * calls this only when the take's frame is the earliest source it has.
   */
  noteTake(seat: string, generation: number): void {
    if (this.#armed === null || this.#armed.seat !== seat) return;
    // **The take's own frame wins over a record draw**: the record may still
    // be showing the previous take when the arm is set, and the frame that
    // answers this page's own start is the current number.
    this.#armed.generation = generation;
  }

  /**
   * The core ended a take on `seat` as cancelled: nothing lands for it, so
   * the arm goes with it.
   *
   * **Only when the frame can be this arm's take.** A stale cancelling frame
   * for an earlier generation - a patch-to-frame gap on the same seat - must
   * not disarm the newer take whose landing is still coming; an arm with no
   * generation yet has nothing to compare and is dropped, since its take is
   * this page's own.
   */
  cancelled(seat: string, generation: number | null): void {
    if (this.#armed === null || this.#armed.seat !== seat) return;
    if (
      this.#armed.generation !== null &&
      generation !== null &&
      generation !== this.#armed.generation
    ) {
      return;
    }
    this.#armed = null;
  }

  /**
   * A take this page began that will never land - a capture that would not
   * open, a take the reader abandoned - draws its line instead, and the arm
   * goes with it rather than standing for whatever notice arrives next.
   */
  drop(): void {
    this.#armed = null;
  }

  /**
   * **Whether a take this page began has not landed yet.** Its words are
   * still on their way, so a surface about to close under them must wait.
   * Distinct from `holds`, which stays true after a landing this box placed:
   * a page must not wait forever on words already in a box.
   */
  get armed(): boolean {
    return this.#armed !== null;
  }

  /**
   * **Whether the arm stands for THIS seat**, which is what a page's
   * carried-landing guard must ask: an arm begun on one seat (whose session
   * has since gone) must not let a carried landing for another seat place
   * into the box (#3221 review).
   */
  holdsArm(seat: string): boolean {
    return this.#armed !== null && this.#armed.seat === seat;
  }

  /**
   * Whether this box is holding the notice's words: its own take's landing is
   * on its way, or the words were placed here and the notice is the one they
   * came from. The cut row reads this, and it has to read true on every read
   * after the landing, not only on the one that placed them.
   */
  holds(notice: Notice | null): boolean {
    return this.#armed !== null || (notice !== null && noticeIdentity(notice) === this.#placed);
  }

  /**
   * The words this page has to place, once, or `null` when there are none.
   *
   * The rules, in the order they matter:
   *
   * - **A take starting clears what has been placed** - the record's notice
   *   goes with it - so the reader can dictate the same words twice.
   * - **A notice the arm was set UNDER is the previous take's, re-read**:
   *   skipped, not consumed, so the arm survives to the landing it belongs to.
   * - **The arm is spent by the notice, whatever kind it is** - a landed one
   *   places its words, a line is the take's failure - so a later notice meets
   *   no arm and places nothing.
   * - **A landing begun on another surface is not this one's to place**, arm or
   *   none. The record keeps the seat's words until a prompt sends them and
   *   re-hands them as `carried`, so without this the composer takes the review
   *   box's words on the next mount. A record from a server older than the
   *   field says nothing: a live landing is the arm's, and a carried one is
   *   each page's own guard - the composer takes it, as it did before.
   * - **Words this box already took place nothing**: the record hands the same
   *   landing over on every write, and by identity only the words' own take
   *   landing again is a landing of its own.
   *
   * What is NOT here is remembering that the words were placed: that belongs
   * to the box they went INTO, which only the caller knows - a take begun
   * under the dock puts its words in the dock, and the draft's cut row is not
   * about them (`placed`).
   */
  place(seat: string, notice: Notice | null, inFlight: number | null = null): string | null {
    if (seat !== this.#seat) {
      this.#seat = seat;
      this.#placed = null;
    }
    // **The record's own draw of the take feeds the arm its generation.**
    // Every surface passes the in-flight take's number here, so the pairing
    // that proves a carried re-hand this take's own is kept wherever the take
    // is drawn - rather than each surface having to call a second method
    // (#3193 review). Only the arming seat and the first number count.
    if (
      this.#armed !== null &&
      this.#armed.seat === seat &&
      this.#armed.generation === null &&
      inFlight !== null
    ) {
      this.#armed.generation = inFlight;
    }
    if (notice === null) {
      // **The placed memory survives the take's start** (#1360). The words it
      // remembers are still in the box: a carried re-hand of the same notice
      // must not append them a second time, and the same words spoken into a
      // NEW take carry a new generation - a new identity - so dictating them
      // again still lands. (Only the generation-less fallback cannot tell
      // those apart, the skew its doc already accepts.)
      //
      // **The arm keeps the notice it was set under** for the same reason: a
      // whole-record read can re-hand the seat's unsent words after the
      // take's start cleared them, and that re-hand is still the notice the
      // press was made under.
      return null;
    }
    const identity = noticeIdentity(notice);
    if (this.#armed !== null && this.#armed.under === identity) return null;
    // **A carried notice never belongs to a take in flight** (#1360). The
    // seat's unsent words are what the press was made OVER, and a read
    // re-handing them mid-take must not place them over the landing that is
    // coming - nor spend the arm on them, whatever identity the arm was set
    // under (an intervening failed take moves `under` off them).
    //
    // **Unless it is that take's own landing.** A record read can be taken
    // after the landing frame and carry the words back as `carried`, with the
    // frame itself never arriving - and the take's generation, which the page
    // holds while its take is drawn, is what tells its own words from an
    // older re-hand (#2283). Without it the arm stands for ever and the words
    // arrive late or not at all.
    //
    // **And the seat's composer patch takes the take away with it** (#3193):
    // at a landing the whole composer is replaced, which drops the take this
    // page's own capture began, so its re-handed notice arrives with nothing
    // left to match its generation against. The arm still says this page
    // began a take on this seat, the surface says the words were that take's,
    // and the generation the arm kept while the take was drawn is what proves
    // the pairing - accept it as this box's landing rather than refusing it
    // for want of the take the patch removed. A record with no generation
    // (an older server) falls back to the arm, seat and surface alone.
    const ownLanding =
      this.#armed !== null &&
      this.#armed.seat === seat &&
      notice.kind === 'landed' &&
      notice.carried === true &&
      notice.surface === this.#surface &&
      inFlight === null &&
      (notice.generation === undefined ||
        (this.#armed.generation !== null && notice.generation === this.#armed.generation));
    if (
      this.#armed !== null &&
      notice.kind === 'landed' &&
      notice.carried === true &&
      !ownLanding &&
      (inFlight === null || notice.generation !== inFlight)
    ) {
      return null;
    }
    const armed = this.#armed !== null && this.#armed.seat === seat;
    if (armed) this.#armed = null;
    if (notice.kind !== 'landed' || identity === this.#placed) return null;
    // **A landing begun on another surface places nothing here**.
    // Spent above, so the arm this surface set for a take that never landed
    // (its stream was the one refused) cannot ride a later notice of its own.
    if (notice.surface !== undefined && notice.surface !== this.#surface) return null;
    // **The seat's carried words are any page's to place** (#1360): a page
    // that reloaded between the landing and the send never armed, and these
    // are the same words it would have placed live. A LIVE landing stays the
    // dictating page's own - every other page meets it unarmed and places
    // nothing (#1358's rule, and what keeps words already sent from coming
    // back).
    if (!armed && notice.carried !== true) return null;
    // **A carried notice places only on the client that dictated it.** The
    // record re-hands the seat's landed words to every reader, so without this
    // check a web dictation lands in the desktop's composer as well, and the
    // words pile up when the reader goes to the other client. The generation
    // this client last dictated on the seat is what tells its own re-hand from
    // another client's.
    // A take in flight already proves the words are this client's own. Only
    // the reload case - no take in flight - needs the stored generation. A
    // server older than the generation field cannot route per client, so its
    // re-hand places as it always did. **This page's own landing needs no
    // stored generation either**: the arm is fresher proof than storage, and
    // the first take on a fresh install has none to compare against (#3193).
    if (
      notice.carried === true &&
      inFlight === null &&
      !ownLanding &&
      notice.generation !== undefined
    ) {
      if (notice.generation !== lastTake(seat)) return null;
    }
    // **Every landing this page places seeds the generation a reload reads**,
    // whether a take was in flight or the start and end folded into one write.
    // Seeding only from `inFlight` leaves a fold take unrecorded, and a reload
    // after it would find no generation to match and drop the re-handed words.
    if (notice.generation !== undefined) keepTake(seat, notice.generation);
    return notice.text;
  }

  /** These words are this box's now, which is what its cut row reads. */
  placed(notice: Notice | null): void {
    if (notice === null) return;
    this.#placed = noticeIdentity(notice);
  }
}
