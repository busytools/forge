/**
 * The bound on a subscription's first read.
 *
 * **A subscribe is answered or refused, and nothing in the protocol bounds
 * how long that takes.** Every re-ask the client makes before this bound is
 * driven by something ARRIVING - a reconnect, a page's own refresh, or a
 * patch that skipped a version - so a first snapshot lost on a live socket
 * would leave the store loading for as long as the connection lives: the
 * page waits at "Reading the fleet..." with nothing to ask again, on the
 * phone over LAN and WireGuard alike, and only a reconnect or a page's own
 * refresh heals it. A passing patch does not: while the store is loading it
 * is held until the answer seeds the store.
 *
 * Three words, kept apart: a CHECK is the bound's timer running out for a
 * subject still loading; a RE-ASK is the `refresh` shape it may then send -
 * an unsubscribe and a subscribe, which the server counts evenly, so a re-ask
 * leaves no surplus watch behind; and a DEFER is a check that re-arms
 * without asking.
 *
 * **A RECORD subject is the string arm of `Subject`** (`protocol.ts`) -
 * `home`, `archived`, `dictate`, `dictate_models`, `extensions` - **or the
 * board's project object**, `{ board: { org, name } }`. A SEAT is the object
 * that carries a `session`. The deferral below belongs to the record arm
 * alone.
 *
 * **A check re-asks for a LOST answer, and a link that is still delivering
 * has not lost one - for a RECORD subject.** While bytes keep crossing on the
 * connection, a record's whole read is queued behind them; a re-ask
 * stacks a second whole record behind its own answer and makes the slow link
 * slower. Measured on the phone: five ~364 KB board whole reads in seven
 * minutes on one connection, the second one bound after the first, while the
 * link was still delivering a seat frame (186 KB on the wire) ahead of it.
 *
 * **A seat does not defer on that evidence.** Its read is the composer's
 * input gate - the read wait replaces the field with a status line - and
 * #2561 already traded exactly one re-ask for a lost first answer; holding a
 * person's input for the slow beat is a different change, decided on its
 * own. So a seat keeps its one re-ask at [`READ_BOUND_MS`] and the slow beat
 * after it, delivering link or not.
 *
 * **The evidence is the connection's, not the subject's.** The queue is the
 * connection's - the measured frame that delayed the board was a seat's - so
 * any delivery counts for a named subject's read. A frame last heard within
 * one [`READ_BOUND_MS`] defers the check; the shell's liveness beat, fifteen
 * seconds wide against the five-second bound, can defer at most one check on
 * an idle link. A frame still CROSSING defers only where the
 * transport reports bytes as they move: the shell does (`client://progress`,
 * on a two-second cadence, from the byte counter under the socket). The
 * browser sees whole messages only, so one web frame crossing longer than
 * the bound with nothing else delivered is not covered and is re-asked
 * once; the measured incident was on the shell transport, which the phone
 * runs.
 *
 * **A re-ask costs the whole subject again, and a deferral span is the slow
 * beat's own.** A re-ask is a fresh subscribe, so the server re-reads,
 * re-encodes and re-sends the subject - 2.4-3.7 MB on a busy seat - and the
 * new answer queues behind the one already on its way; measured on a
 * WireGuard client (#2561), a fixed 5 s cadence against answers taking 2-18 s
 * sent 7-8 whole re-subscribes per busy seat visit and held the tunnel at
 * 0.13-0.34 MB/s. So on a delivering link the check repeats every
 * [`READ_BOUND_MS`] (5 s) up to [`SLOW_RETRY_MS`] (60 s) worth of them, then
 * re-asks; the span is spent, and every later check asks once per
 * [`SLOW_RETRY_MS`], so a lost answer on a busy link is asked as often as
 * the slow beat always asked it. A quiet link re-asks at its first check. A
 * page's own fresh ask starts the count over.
 *
 * **The store is the state the bound reads**, so nothing else has to track
 * it: `ready` and `refused` are answers and only `loading` is a read still
 * owed, and an answer or a refusal is what ends the checks. A subject with
 * no store is asked for by nobody and is left alone - a visited seat keeps
 * its store, so a seat's read is bounded for the connection's life.
 *
 * **Every read gets the same bound, the review page's own included.** A
 * review read answers the base it last checked and refreshes off the read, so
 * the ordinary case has no server-side wait; a seat with no session is the
 * one exception, where the read carries the base check itself. That wait is
 * bounded server-side, and the slow-beat trade above is what covers it: a
 * check can land inside the wait and buy one extra record, never a storm.
 */

import type { Subject } from './protocol';
import { subjectKey } from './protocol';
import type { Stores } from './stores';

/** Whether a subject is a seat's, which is the one arm whose read never
 *  defers: its wait is the composer's input gate rather than a record. */
function isSeat(what: Subject): boolean {
  return typeof what === 'object' && 'session' in what;
}

/**
 * How long a read may go unanswered before it is asked again.
 *
 * The same figure as the greeting's own deadline (`attempt.ts`'s
 * `HANDSHAKE_MS`), which is this rule one step earlier: a socket that opened
 * and then said nothing. Far above a healthy read - the live fleet's whole
 * home encodes in 8-333 ms, measured across warm and cold reads - and long
 * enough that an answer merely crossing a slow link has a chance to land
 * before the read is presumed lost.
 */
export const READ_BOUND_MS = 5_000;

/**
 * The span a read may defer for, and the wait between checks after a re-ask.
 *
 * **A delivering link defers a named subject's checks for this span before
 * its first re-ask**, and a check that has re-asked then waits this long
 * again; a quiet link re-asks at its first check, and a seat's read always
 * does. Sixty is more than three times the slowest
 * whole-record answer measured on the link behind #2561 (2-18 s), so the
 * beat never lands on an answer still travelling - the five-second check
 * can - and a read that is genuinely wedged costs one whole record a minute,
 * a rounding error beside the storm it replaces.
 *
 * **The trade is recovery time for a lost answer.** A lost answer on a quiet
 * link is found by the first check at five seconds; one lost while the link
 * keeps delivering is found at this beat.
 *
 * **A reopen, not this beat, is the ordinary recovery.** The desktop drops
 * every timer on each `closed`, so a drop that reaches the page arms a fresh
 * check on open. A transition it reads as `open` without ever reading
 * `closed` leaves a held timer standing, and a loading page then waits up to
 * it.
 */
export const SLOW_RETRY_MS = 60_000;

export class ReadBounds {
  private readonly timers = new Map<string, ReturnType<typeof setTimeout>>();

  /**
   * Checks a still-loading read has spent DEFERRING while the link kept
   * delivering, per subject. **A late answer is not a lost one**, and the
   * cap is what keeps "not lost" from becoming "never asked": once the
   * span's deferrals are spent the slow beat takes over.
   */
  private readonly late = new Map<string, number>();

  /**
   * When each subject's deferral span began: the clock of its first
   * deferral. **Two bounds end the span, and the count is the one on-time
   * checks meet.** At the shipping pair (5 s, 60 s) the twelfth check lands
   * eleven deferrals in, at 55 s, and its count alone ends the span at one
   * slow beat from the ask; the wall clock is what a throttled page (a
   * hidden tab) cannot stretch, ending the span on its first late check at
   * `slowMs` or more. The count is also the backstop for a clock that
   * steps backwards. A forward step ages both this clock and the delivery
   * window, so it can end a span or read a fresh frame as stale, once per
   * step - wall time is what a hidden tab cannot stretch, and that is the
   * trade taken here.
   */
  private readonly spanStart = new Map<string, number>();

  /**
   * Subjects on the slow beat: every check from here re-asks at the beat
   * until an answer or a fresh ask. **A quiet link's first check spends it
   * too** - no span ran there, and the report stays silent for that case -
   * so the set means "no more deferrals", not "a span elapsed". **Kept
   * apart from `late`** so the span's own deferral count survives for the
   * report rather than being overwritten by a sentinel.
   */
  private readonly spent = new Set<string>();

  /**
   * `reask` is the connection's own refresh: the pair that asks for a
   * subject again without changing how many times it is watched, answering
   * whether the ask really went - a connection that is down or closed has
   * nothing to ask on, and a bound may not re-arm for a read it did not ask.
   *
   * `lastHeard` is the connection's inbound clock, and it is what tells a
   * LATE answer from a LOST one for a named subject: frames arriving on the
   * same ordered connection mean that subject's whole read is queued behind
   * them, and a re-ask would stack a second whole record behind its own
   * answer - the storm measured on the phone (five 364 KB board reads in
   * seven minutes, the second one bound after the first, on a link
   * delivering a seat frame of 186 KB on the wire ahead of it). A seat's
   * read never defers, and `null` is a caller with no clock, which reads as
   * quiet, so every check re-asks as it always did.
   *
   * `report` is where a spent span's line goes. **It is a development aid,
   * not the durable record**: the page's sink is `console.warn`, and a
   * release webview has no console attached. The durable evidence that a
   * read went unanswered is the client perf log's own - a subscribe write
   * with no snapshot behind it.
   */
  constructor(
    private readonly stores: Stores,
    private readonly reask: (what: Subject) => boolean,
    private readonly boundMs: number = READ_BOUND_MS,
    private readonly slowMs: number = SLOW_RETRY_MS,
    private readonly lastHeard: () => number | null = () => null,
    private readonly report: (why: string) => void = () => {},
  ) {}

  /**
   * A read just went out for `what`: bound it.
   *
   * **This arms the read's first check at [`READ_BOUND_MS`].** A quiet
   * link's check re-asks, then waits [`SLOW_RETRY_MS`]; a delivering link
   * defers a named subject's checks for a span of them. A seat's read always
   * re-asks at its first check. An answer ends the bound either way, and a
   * fresh ask starts the deferral count over. Any timer a previous read of
   * the subject left is replaced, because it is not this read's to keep.
   */
  arm(what: Subject, afterMs: number = this.boundMs): void {
    // A fresh ask starts the deferral span over: the read it bounds is a
    // new one, and the span measures this read, not the subject's history.
    this.late.delete(subjectKey(what));
    this.spanStart.delete(subjectKey(what));
    this.spent.delete(subjectKey(what));
    this.schedule(what, afterMs);
  }

  /** An answer landed for `what` - a snapshot, or a refusal in its own words. */
  clear(what: Subject): void {
    this.clearKey(subjectKey(what));
  }

  /** The same, for a caller holding the key a refusal arrives under. */
  clearKey(key: string): void {
    this.late.delete(key);
    this.spanStart.delete(key);
    this.spent.delete(key);
    this.clearTimer(key);
  }

  /**
   * Re-arm the bound for every subject still waiting for its first answer and
   * holding no timer.
   *
   * **A connection that opens after the bound fired has nothing owed on it.**
   * The subscribe was queued while the socket was down and goes out when it
   * opens; if that first snapshot is lost, no timer remains to ask again. So
   * the shell's connection calls this on open: a loading subject with no
   * timer gets a check, and a subject already answered is left alone. The
   * web transport needs no call - its `onopen` arms every held subject
   * through its own ask.
   *
   * **A timer that survived the transition is not shortened.** The desktop
   * drops every timer on each `closed`, so a reopen that reads `closed` then
   * `open` arms a fresh check. A transition read as `open` alone leaves a
   * held timer standing, and a loading page can wait up to the beat; asking
   * sooner would buy an extra whole record per reconnect on exactly the slow
   * link this bound stopped feeding.
   */
  rearmLoading(): void {
    for (const subject of this.stores.subjects()) {
      const key = subjectKey(subject);
      if (this.timers.has(key)) continue;
      if (this.stores.get(subject)?.state().kind === 'loading') {
        this.arm(subject, this.boundMs);
      }
    }
  }

  /**
   * Drop every timer: the connection this bound was made for is gone.
   *
   * The desktop calls this on each `closed`, which a transient drop reports
   * too, so the next open arms its subjects afresh.
   */
  stop(): void {
    for (const held of this.timers.values()) clearTimeout(held);
    this.timers.clear();
    this.late.clear();
    this.spanStart.clear();
    this.spent.clear();
  }

  /**
   * How many checks a deferral span holds, the last of which re-asks: the
   * slow beat's own span, so a lost answer on a busy connection is still
   * asked as often as the slow beat always asked it. At the shipping pair
   * (5 s, 60 s) the span is twelve checks - eleven deferrals, then the
   * re-ask.
   *
   * The floor of two guarantees a delivering read at least one deferral in
   * a configuration whose slow beat is no longer than its bound, where
   * `ceil` alone would be one and the first check would ask. The shipping
   * pair never reaches it.
   */
  private deferralSpan(): number {
    return Math.max(2, Math.ceil(this.slowMs / this.boundMs));
  }

  /** Arm one check for `what`, `after` ms from now, replacing any timer held. */
  private schedule(what: Subject, after: number): void {
    const key = subjectKey(what);
    this.clearTimer(key);
    this.timers.set(
      key,
      setTimeout(() => this.expired(key, what), after),
    );
  }

  private clearTimer(key: string): void {
    const held = this.timers.get(key);
    if (held === undefined) return;
    clearTimeout(held);
    this.timers.delete(key);
  }

  private expired(key: string, what: Subject): void {
    this.timers.delete(key);
    const store = this.stores.get(what);
    if (store === undefined) return;
    if (store.state().kind !== 'loading') return;
    // **A link still delivering has not lost THIS answer** - but only a
    // record subject defers on that evidence. Its read feeds a loading line,
    // and one whole read queued behind a crossing frame is the storm the
    // phone measured. A seat's read is the composer's input gate, and #2561
    // already traded exactly one retry for a lost first answer; holding that
    // input for a beat is a different change, and not this one.
    const heard = this.lastHeard();
    const delivering = !isSeat(what) && heard !== null && Date.now() - heard < this.boundMs;
    const deferred = this.late.get(key) ?? 0;
    const onBeat = this.spent.has(key);
    const since = this.spanStart.get(key);
    const elapsed = since === undefined ? 0 : Date.now() - since;
    if (!onBeat && delivering && elapsed < this.slowMs && deferred + 1 < this.deferralSpan()) {
      if (since === undefined) this.spanStart.set(key, Date.now());
      this.late.set(key, deferred + 1);
      this.schedule(what, this.boundMs);
      return;
    }
    this.late.delete(key);
    // Only a re-ask that really went leaves a read owed; re-arming for one
    // that could not go would tick forever for a subject nothing can answer,
    // and a closed connection's re-ask is exactly that case - which is what
    // keeps the chain from outliving its `stop` without a flag to say so.
    if (!this.reask(what)) return;
    // **The read is on the slow beat before anything that can throw runs.**
    // The span is spent: every check from here is the beat's, so the next
    // expiry asks without deferring again, and a page's fresh ask clears the
    // mark. A read still unanswered after its span is slow rather than lost,
    // and another whole record queued behind the answer already on its way
    // would only make it later (#2561).
    this.spent.add(key);
    this.schedule(what, this.slowMs);
    // **A span spent while the link delivered is a read the link did not
    // answer, and it is asked again above.** The quiet link's first check is
    // the ordinary lost-answer path and says nothing; a read that spent its
    // whole span - by the clock or by the count - is the one an operator
    // should be able to see while a page sits on "Reading...". Once per
    // span: the beat's later checks say nothing new, and a span that ended
    // early on a quiet link was an ordinary slow answer, not this. The
    // report goes last, with the beat already holding the read: the sink is
    // a caller's function, and one that throws must not strand the subject.
    if (
      !onBeat &&
      since !== undefined &&
      (elapsed >= this.slowMs || deferred + 1 >= this.deferralSpan())
    ) {
      // `lastHeard()` is typed `number | null`, so the age has to narrow
      // the clock; no shipped transport clears it mid-span, and "unknown"
      // is the type's allowance rather than a state a page reaches today.
      this.report(
        `the ${key} read was not answered across its deferral span ` +
          `(${deferred} check${deferred === 1 ? '' : 's'} deferred, last delivery ` +
          `${heard === null ? 'unknown' : `${Date.now() - heard} ms`} ago)`,
      );
    }
  }
}
