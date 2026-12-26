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

/** The namespace a seat's landed take proof lives under. */
const LAST_TAKE_PREFIX = 'forge.dictate.take.';

/** The server run the stored takes belong to. */
const BOOT_KEY = 'forge.dictate.boot';

/**
 * The generation of the last take this client dictated on a seat whose words
 * it has taken, kept in the browser's own storage so a reload finds it. It is
 * what tells a carried notice this client's own from another client's on the
 * same seat: the record re-hands landed words to every reader of the seat, and
 * without this a web dictation lands in the desktop's composer as well.
 */
function lastTakeKey(seat: string): string {
  return `${LAST_TAKE_PREFIX}${seat}`;
}

/**
 * The generation of a take this client has BEGUN on a seat and not yet seen
 * land: the proof a page rebuilt mid-take needs, before any placement has had
 * a chance to write the landed key.
 *
 * **Its own key, not the landed one.** A take begun over an earlier landing's
 * unsent words must not displace their proof: the later take may never land
 * (a cancel, or a capture the phone dropped), and the seat then re-hands the
 * earlier words to a rebuilt page - which must still be able to prove them.
 */
function pendingTakeKey(seat: string): string {
  // **Its own prefix, not a suffix on the landed key**: a seat's label is
  // arbitrary, so `fix` and `fix.pending` would otherwise share one key.
  return `forge.dictate.pending.${seat}`;
}

/**
 * Remember which server run this page is talking to.
 *
 * **A restart starts the take generations at 1 again**, while this browser's
 * storage survives - so a generation kept from the last run can match a fresh
 * take's number and let another client's carried words land here. The boot id
 * is what tells the runs apart, and every stored take carries the id it was
 * written under: a value from another run never matches whoever reads it,
 * whatever order this write and a take's own write happen to land in.
 */
export function rememberBoot(bootId: string): void {
  try {
    globalThis.localStorage?.setItem(BOOT_KEY, bootId);
  } catch {
    // Storage refused; the guard fails closed on its own.
  }
}

/**
 * Forget the run this page is on.
 *
 * **The socket left `open`, and the run a reconnect names is not known until
 * its home answer lands.** A reconnect's seat answer can arrive first, and a
 * stored proof compared against the run no longer connected could match a
 * restarted server's reused generation; refused until the run is named, the
 * words wait on the seat's record for the next read instead.
 */
export function forgetRun(): void {
  try {
    globalThis.localStorage?.removeItem(BOOT_KEY);
  } catch {
    // Storage refused; the tag comparison keeps whatever it held.
  }
}

/** The server run this page last heard, or an empty tag when it has heard none. */
function currentBoot(): string {
  try {
    return globalThis.localStorage?.getItem(BOOT_KEY) ?? '';
  } catch {
    return '';
  }
}

/**
 * The run the boot key named when this module loaded, or null when it named
 * none.
 *
 * **The bare-value migration below is safe only for the run the value was
 * written under.** The build that wrote bare generations wiped them on every
 * run change, so a bare value still present at load belongs to the run the
 * boot key named then; a boot key naming another run by the time this page
 * hears one means the server restarted while the page was closed, and the
 * value is that other run's. **Once the home answer writes the new run into
 * the boot key, a later load would see the value and the key agree**, so a
 * refusal must remove the value rather than leave it for that load to adopt.
 */
const RUN_AT_LOAD: string | null = bootAtLoad();

function bootAtLoad(): string | null {
  try {
    const stored = globalThis.localStorage?.getItem(BOOT_KEY);
    return stored === null || stored === undefined || stored === '' ? null : stored;
  } catch {
    return null;
  }
}

/**
 * The generation under `key`, or null when nothing this run wrote is stored.
 *
 * A take is stored as `<boot id>:<generation>`; a value written under another
 * run - or in the window before this page heard the run it is on - is not
 * this run's, and refusing it is what keeps a restarted server's reused
 * numbers from placing another client's words here.
 */
function storedTake(key: string): number | null {
  try {
    const storage = globalThis.localStorage;
    const raw = storage?.getItem(key);
    if (raw === null || raw === undefined) return null;
    const at = raw.lastIndexOf(':');
    if (at < 0) {
      // **A value the previous build wrote**, adopted for one release. That
      // build stored a bare generation and wiped the seat's takes whenever
      // the run changed, so a bare value still present when this page loaded
      // belongs to the run the boot key named then - and a boot key naming
      // another run, or none at all, leaves no run to attribute it to.
      // **Only the run named at load can adopt it**, and every refusal
      // removes the value so a later load under the new run cannot adopt it
      // as its own.
      if (RUN_AT_LOAD === null || currentBoot() !== RUN_AT_LOAD) {
        storage?.removeItem(key);
        return null;
      }
      const previous = Number(raw);
      if (!Number.isFinite(previous)) {
        storage?.removeItem(key);
        return null;
      }
      // Adopt the value under its own run tag, so it is no longer bare.
      storage?.setItem(key, `${RUN_AT_LOAD}:${previous}`);
      return previous;
    }
    if (raw.slice(0, at) !== currentBoot()) return null;
    const value = Number(raw.slice(at + 1));
    return Number.isFinite(value) ? value : null;
  } catch {
    // A refused read looks the same as "this client never dictated", so a
    // carried notice from this seat is refused. Say so rather than blaming
    // the other client for words of ours.
    console.warn('dictation: storage refused the read, so a carried take cannot be matched');
    return null;
  }
}

function lastTake(seat: string): number | null {
  return storedTake(lastTakeKey(seat));
}

function pendingTake(seat: string): number | null {
  return storedTake(pendingTakeKey(seat));
}

function keepTake(seat: string, generation: number): void {
  try {
    const storage = globalThis.localStorage;
    storage?.setItem(lastTakeKey(seat), `${currentBoot()}:${generation}`);
    // The take has landed, so its start-frame proof is spent - and only the
    // take that landed may clear it: a later take in flight keeps its own.
    if (pendingTake(seat) === generation) storage?.removeItem(pendingTakeKey(seat));
  } catch {
    // The arm guards this session, but a reload loses it: a refused write
    // means the words will not be placed back. Say so rather than dropping
    // them silently.
    console.warn('dictation: storage refused the take, so a reload cannot place its words');
  }
}

/** A take this client has begun and not seen land: the pre-placement proof. */
function keepPending(seat: string, generation: number): void {
  try {
    // **Written once per take, not once per repaint.** The record draw feeds
    // this on every write, and a live take's level frames repaint at the
    // server's own cadence; an unchanged generation is already the proof.
    if (pendingTake(seat) === generation) return;
    globalThis.localStorage?.setItem(pendingTakeKey(seat), `${currentBoot()}:${generation}`);
  } catch {
    // The arm still guards this session; only a reload mid-take is left with
    // no proof, which is the take-start write failing closed.
    console.warn('dictation: storage refused the take, so a reload cannot place its words');
  }
}

/**
 * What a notice IS, for a memory that has to tell one from another.
 *
 * A landed notice is the take's `generation` where the record carries it: two
 * notices with the same words are the same notice only when their takes are,
 * which is what tells a landing the record re-hands from a take that spoke the
 * same words again. **A record from a server older than the field falls back to
 * kind and text**, which cannot tell those two apart - accepted, and the reason
 * the number is carried wherever it crosses.
 *
 * **A line notice carries its tone and text beside its generation.** Every
 * refused start is stamped generation 0, so the generation alone cannot tell
 * two refusals apart: a second refused take would share the first's identity
 * and read as the notice the arm was set under, never reaching the surface.
 */
export function noticeIdentity(notice: Notice): string {
  if (notice.kind === 'line') {
    const generation = notice.generation === undefined ? '' : `:${String(notice.generation)}`;
    return `line:${notice.tone}:${notice.text}${generation}`;
  }
  if (notice.generation !== undefined) return `take:${String(notice.generation)}`;
  return `landed:${notice.text}`;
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
   * take's own end frame clears it from the record before the seat patch
   * carrying the landed words arrives, so the take whose generation would
   * prove the pairing is gone by the time the notice is. Read off the record
   * while the take is drawn, it is kept here - and a re-hand whose generation
   * differs is another take's words, however much the surface matches.
   */
  #armed: {
    seat: string;
    under: string | null;
    generation: number | null;
    /** The run the generation was learned under: a take is its run's own. */
    boot: string;
  } | null = null;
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
   * there left the new take's own words nowhere to go. `under` answers
   * whether a notice is that one, so a surface does not route it either.
   */
  arm(seat: string, under: Notice | null): void {
    this.#armed = {
      seat,
      under: under === null ? null : noticeIdentity(under),
      generation: null,
      boot: currentBoot(),
    };
  }

  /**
   * Whether `notice` is the notice the arm was set UNDER: the previous take's,
   * re-read by a record write before this take's own start cleared it.
   *
   * **`place` skips that notice so the arm survives, and a surface must not
   * route it as this take's outcome either**: a declined line redrawn from the
   * old notice would spend the take's destination mark and pull the card off
   * the box the reader pressed while the capture is still opening. The live
   * take's own generation, when the record carries one, is part of the
   * identity - a same-worded line from the new take reads as its own.
   */
  under(notice: Notice | null): boolean {
    if (notice === null || this.#armed === null) return false;
    return this.#armed.under === noticeIdentity(notice);
  }

  /**
   * The take's own start frame named its `generation`: the arm keeps it, so a
   * carried re-hand can be proved this take's own even when the seat's record
   * never drew the take - a busy seat whose first whole read has not landed
   * drops the take frames, and a fresh install has no stored generation to
   * fall back on (#3193 review).
   *
   * **The frame is proof because it reaches only the connection that began
   * the take**: the server routes every `Dictate*` update to its take's
   * initiator (`ours_to_hear` in the transport), so another client's start
   * frame never arrives here.
   *
   * **What the stored copy buys depends on the surface.** A box that can
   * place a carried re-hand after a rebuild (the composer's draft) lands the
   * words with it; a surface whose box cannot be named after a reload - it
   * drops an unarmed carried notice by its own rule - still uses the
   * generation while its arm stands, for a take the record never drew.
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
    this.#armed.boot = currentBoot();
    // **The proof outlives the page.** A phone reclaiming the app, or any
    // reload, throws the arm away while the take is still transcribing; the
    // record then re-hands the words as `carried`, and storage is the only
    // generation left to prove them this client's own. The start frame is
    // received only on the connection that began the take, so it is that
    // proof, and keeping it here is what lets a rebuilt page place the words
    // instead of refusing them for want of a take it can no longer see. It
    // is kept under the in-flight key, so a take that never lands leaves an
    // earlier landing's landed proof standing.
    keepPending(seat, generation);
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
   * The box sent the words a landing put in it: a prompt, or an answer that
   * carried them. The stored proof exists for words a page lost while they
   * were still unsent (#1360), and a send ends that - so the proof is spent
   * and a page that comes later refuses the record's carried re-hand of them.
   *
   * **Only the take whose words left is spent.** `identity` is that notice's
   * own identity, and the stored landed proof is removed only when it names
   * the same take: a newer landing that overwrote the seat's record while the
   * box sent an older one is still unsent, and its proof must stand.
   *
   * **Only the landed proof goes.** A take still in flight keeps its own:
   * sending an earlier landing's words says nothing about the take being
   * transcribed now, whose resume must still be able to place it.
   *
   * **The in-memory placed memory stays.** The same page must still refuse a
   * re-hand of the notice it already took, whatever the storage now holds.
   */
  sent(seat: string, identity: string | null): void {
    if (identity === null) return;
    // **Only a take's own identity names a stored proof.** A generation-less
    // notice (an older server) carries an identity like `landed:<text>`, and
    // its text can end in a number; reading that as a take would clear a
    // proof nobody sent.
    if (!identity.startsWith('take:')) return;
    const take = Number(identity.slice('take:'.length));
    if (!Number.isInteger(take)) return;
    try {
      // Read through the run's own tag: a proof another run wrote is not
      // this take's, and removing it would erase a fresh run's own words.
      if (lastTake(seat) !== take) return;
      globalThis.localStorage?.removeItem(lastTakeKey(seat));
    } catch {
      // Storage refused; this page's `#placed` still refuses the re-hand.
    }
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
    //
    // **And it is the other source of the stored proof.** A take released
    // before its own start frame reached the page - the socket was down at
    // the press, and the queued stop went out with the start - never reaches
    // `noteTake`; the record still draws it, and that draw is this
    // connection's own take, because take frames route to the initiator
    // alone. Keeping it here is what lets a rebuilt page prove the words.
    if (inFlight !== null) {
      if (this.#armed !== null && this.#armed.seat === seat && this.#armed.generation === null) {
        this.#armed.generation = inFlight;
        this.#armed.boot = currentBoot();
      }
      keepPending(seat, inFlight);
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
    // **Unless it is that take's own landing, on the arm's own seat.** A
    // record read can be taken after the landing frame and carry the words
    // back as `carried`, with the frame itself never arriving - and the
    // take's generation, which the page holds while its take is drawn, is
    // what tells its own words from an older re-hand (#2283). Without it the
    // arm stands for ever and the words arrive late or not at all. **The
    // drawn take is the PICKED seat's, though**: while the arm stands on
    // another seat, that seat's stale take can carry the same number and a
    // matching notice, so the exception is gated on the arm's seat - any
    // standing arm refuses another seat's carried notice (#3221 review).
    //
    // **And the take's own end frame takes it away** (#3193): at a landing
    // the seat's record drops the take it drew, so the re-handed notice can
    // arrive with nothing left to match its generation against. The arm still
    // says this page began a take on this seat, the surface says the words
    // were that take's, and the generation the arm kept while the take was
    // drawn is what proves the pairing - accept it as this box's landing
    // rather than refusing it for want of the take the end frame cleared. A
    // record with no generation (an older server) falls back to the arm, seat
    // and surface alone.
    const ownLanding =
      this.#armed !== null &&
      this.#armed.seat === seat &&
      // **The arm is this run's own**: a restart reuses generation numbers,
      // and an arm kept across it must not prove another client's take.
      this.#armed.boot === currentBoot() &&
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
      !(this.#armed.seat === seat && inFlight !== null && notice.generation === inFlight)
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
    //
    // **Two proofs are this client's**: the generation of a landing it has
    // taken (the landed key), and the generation of a take it has begun and
    // not yet seen land (the in-flight key). The second is what a page
    // rebuilt mid-transcription has, and it must not be narrowed to the
    // newest take - an earlier landing's words may still be the seat's,
    // waiting for a page that can place them.
    if (
      notice.carried === true &&
      inFlight === null &&
      !ownLanding &&
      notice.generation !== undefined
    ) {
      const mine = notice.generation === lastTake(seat) || notice.generation === pendingTake(seat);
      if (!mine) return null;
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
