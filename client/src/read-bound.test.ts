/**
 * The bound on a subscription's first read: a check runs when the bound runs
 * out for a subject still loading. A quiet link's check re-asks; a delivering
 * link defers a NAMED subject's checks for up to a slow beat's span, after
 * which the beat re-asks once per span until an answer lands. A seat's read
 * never defers: its first check always re-asks.
 */
import { afterEach, describe, expect, it, vi } from 'vitest';

import { Stores } from './stores';
import { READ_BOUND_MS, ReadBounds, SLOW_RETRY_MS } from './read-bound';
import type { Subject } from './protocol';

const HOME: Subject = 'home';
const BOARD: Subject = { board: { org: 'TestOrg', name: 'proj' } };

/** A `Stores` plus the bound over it, with the re-ask recorded. */
function bounded(
  boundMs = READ_BOUND_MS,
  slowMs = SLOW_RETRY_MS,
  heard: () => number | null = () => null,
) {
  const stores = new Stores();
  const asked: Subject[] = [];
  const reported: string[] = [];
  const bounds = new ReadBounds(
    stores,
    (what) => {
      asked.push(what);
      return true;
    },
    boundMs,
    slowMs,
    heard,
    (why) => reported.push(why),
  );
  return { stores, bounds, asked, reported };
}

afterEach(() => {
  vi.useRealTimers();
});

describe('a read armed again', () => {
  /**
   * **A second arm replaces the first timer, never stacks.** Every ask a
   * subject gets re-arms its read, and two timers would ask twice for one
   * check.
   */
  it('asks once when the same subject is armed twice', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded();
    stores.open(HOME);
    bounds.arm(HOME);
    bounds.arm(HOME);

    vi.advanceTimersByTime(5_000);
    expect(asked, 'one check, not one per arm').toEqual([HOME]);
  });
});

describe('a read on a link that is still delivering', () => {
  /**
   * **A late answer is not a lost one.** Frames crossing in order mean the
   * subject's whole read is queued behind them; a check that re-asks stacks
   * a second whole record behind its own answer - the storm measured on the
   * phone (five 364 KB board reads in seven minutes, the second one
   * bound after the first).
   */
  it('does not re-ask while the link keeps delivering', () => {
    vi.useFakeTimers();
    let heardAgo = 500;
    const { stores, bounds, asked, reported } = bounded(5_000, 60_000, () => Date.now() - heardAgo);
    stores.open(HOME);
    bounds.arm(HOME);

    vi.advanceTimersByTime(5_000);
    expect(asked, 'a delivering link re-asked a read it had not lost').toEqual([]);

    // The frames stop and the answer still has not come: now it is lost.
    heardAgo = 20_000;
    vi.advanceTimersByTime(5_000);
    expect(asked, 'a quiet link left a lost read unanswered').toEqual([HOME]);
    // **A span cut short by a quiet link is an ordinary slow answer**, not
    // one the link failed to deliver across its span, and it says nothing.
    expect(reported, 'a partial span was reported as a spent one').toEqual([]);

    // **The window is strict, at the bound itself**: a frame exactly one
    // bound old is past the evidence, so the boundary belongs to the lost
    // side.
    heardAgo = 5_000;
    bounds.arm(HOME);
    vi.advanceTimersByTime(5_000);
    expect(asked, 'a frame exactly one bound old still deferred').toEqual([HOME, HOME]);
  });

  /**
   * **A seat's read never defers.** The seat's read wait is the composer's
   * input gate, so its recovery stays the one retry #2561 traded for a lost
   * first answer; a delivering link does not hold that input for a beat.
   */
  it("re-asks a seat's read at its first check, delivering or not", () => {
    vi.useFakeTimers();
    const seat: Subject = { session: { org: 'TestOrg', project: 'proj', label: 'orchestrator' } };
    const { stores, bounds, asked } = bounded(5_000, 60_000, () => Date.now() - 500);
    stores.open(seat);
    bounds.arm(seat);
    vi.advanceTimersByTime(5_000);
    expect(asked, "a seat's first answer was presumed late, not lost").toEqual([seat]);
  });

  /**
   * **A board read is a whole record's, not a seat's**, even though its
   * subject is the other object arm: a delivering link defers its checks the
   * way it defers the home's. Treating it as a seat would re-ask a capped
   * project's whole board at every check while its first answer is still
   * crossing.
   */
  it('defers a board read on a delivering link, as a record read', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(5_000, 60_000, () => Date.now() - 500);
    stores.open(BOARD);
    bounds.arm(BOARD);
    vi.advanceTimersByTime(5_000);
    expect(asked, 'a board read was re-asked at its first check on a delivering link').toEqual([]);
  });

  /**
   * **The slow beat has the last word.** Deliveries can only defer a re-ask
   * to the beat that already existed; a read lost on a busy connection is
   * still asked once per beat.
   */
  it('gives the slow beat the last word on a busy link', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked, reported } = bounded(5_000, 60_000, () => Date.now() - 500);
    stores.open(HOME);
    bounds.arm(HOME);

    vi.advanceTimersByTime(5_000);
    expect(asked, 'the first check read a late answer as lost').toEqual([]);

    // **The span is the beat's own.** Eleven deferring checks come before the
    // first re-ask, so nothing is asked at fifty-five seconds.
    vi.advanceTimersByTime(50_000);
    expect(asked, 'a re-ask came before the beat its span promises').toEqual([]);

    vi.advanceTimersByTime(5_000);
    expect(asked, 'the slow beat never took over on a delivering link').toEqual([HOME]);
    // **A span spent while the link delivered is recorded**, so a page stuck
    // on its loading line is distinguishable from a read never armed.
    expect(reported, 'a deferred span went unrecorded').toHaveLength(1);

    // **And the beat keeps its cadence after it.** The span is spent, so the
    // next check asks a beat later rather than deferring a second span.
    vi.advanceTimersByTime(60_000);
    expect(asked, 'the beat doubled its span after its first re-ask').toEqual([HOME, HOME]);
    expect(reported, 'a later beat reported a deferral count it never deferred').toHaveLength(1);
  });

  /**
   * **The span floor keeps one deferral where the arithmetic gives none.**
   * A slow beat no longer than the bound would `ceil` to one check - the
   * first, which would re-ask on a delivering link. The floor of two spends
   * the first check deferring and the second asking.
   */
  it('defers once when the slow beat is no longer than the bound', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(5_000, 5_000, () => Date.now() - 500);
    stores.open(HOME);
    bounds.arm(HOME);
    vi.advanceTimersByTime(5_000);
    expect(asked, 'the floor skipped its one deferral').toEqual([]);
    vi.advanceTimersByTime(5_000);
    expect(asked, 'a delivering link never asked the read again').toEqual([HOME]);
  });

  /**
   * **The span is capped in wall time as well as in its checks.** A hidden
   * tab's timers fire late; a span measured only in checks would stretch
   * over minutes and hold a returning person on the loading line far past
   * the slow beat. The first deferral starts the clock, and `slowMs` later
   * the read is asked - earlier than the checks alone would.
   */
  it('spends the span in wall time when the checks are late', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked, reported } = bounded(5_000, 60_000, () => Date.now() - 500);
    stores.open(HOME);
    bounds.arm(HOME);
    vi.advanceTimersByTime(5_000);
    expect(asked, 'precondition: the first check deferred').toEqual([]);

    // **A throttled tab**: the next check lands a minute of clock after the
    // span began, though only one deferral happened.
    vi.setSystemTime(Date.now() + 56_000);
    vi.advanceTimersByTime(5_000);
    expect(asked, 'a throttled page stretched the span past its wall time').toEqual([HOME]);
    expect(reported, 'the wall span was not reported').toHaveLength(1);
  });

  /**
   * **A clock that steps backwards cannot stretch the span.** The wall gate
   * never fires when `Date.now()` is behind its span start, so the count is
   * what still ends the span at the slow beat's checks.
   */
  it('ends the span by its count when the clock steps backwards', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(5_000, 60_000, () => Date.now() - 500);
    stores.open(HOME);
    bounds.arm(HOME);
    vi.advanceTimersByTime(5_000);
    expect(asked, 'precondition: the first check deferred').toEqual([]);

    // The device clock is corrected ten seconds back mid-span.
    vi.setSystemTime(Date.now() - 10_000);
    vi.advanceTimersByTime(55_000);
    expect(asked, 'a backwards clock step stretched the span').toEqual([HOME]);
  });

  /**
   * **A re-ask that could not go is not reported as one that did.** The
   * report says the read is being asked again, so a closed connection's
   * check - which leaves the read owed with nothing to ask on - logs
   * nothing rather than claiming an ask.
   */
  it('does not report a span whose re-ask could not go', () => {
    vi.useFakeTimers();
    const stores = new Stores();
    const reported: string[] = [];
    const bounds = new ReadBounds(
      stores,
      () => false,
      5_000,
      60_000,
      () => Date.now() - 500,
      (why) => reported.push(why),
    );
    stores.open(HOME);
    bounds.arm(HOME);
    vi.advanceTimersByTime(60_000);
    expect(reported, 'an ask that never went was reported').toEqual([]);
  });

  /**
   * **A report sink that throws must not strand the read.** The span's line
   * is a development aid; the read is already on the slow beat when it goes
   * out, so a sink that throws must not leave the subject owed with no
   * timer behind it.
   */
  it('keeps the slow beat behind a report that throws', () => {
    vi.useFakeTimers();
    const stores = new Stores();
    const asked: Subject[] = [];
    const bounds = new ReadBounds(
      stores,
      (what) => {
        asked.push(what);
        return true;
      },
      5_000,
      60_000,
      () => Date.now() - 500,
      () => {
        throw new Error('the sink throws');
      },
    );
    stores.open(HOME);
    bounds.arm(HOME);
    // The span spends at the twelfth check; the sink throws as it reports.
    expect(() => vi.advanceTimersByTime(60_000), 'the sink did not throw').toThrow(
      'the sink throws',
    );
    expect(asked, 'the span did not re-ask').toEqual([HOME]);

    // The beat still holds the read, so the next slow span asks again.
    vi.advanceTimersByTime(60_000);
    expect(asked, 'a throwing sink cost the read its beat').toEqual([HOME, HOME]);
  });

  /**
   * **A page's own ask starts the deferral count over.** The counters belong
   * to the read, not the subject: a fresh subscribe after a spent span is a
   * new read and may defer again, or a busy link would re-ask it a bound
   * after the page asked.
   */
  it('restarts the deferral count when the page asks again', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(5_000, 60_000, () => Date.now() - 500);
    stores.open(HOME);
    bounds.arm(HOME);
    vi.advanceTimersByTime(55_000);
    expect(asked, 'precondition: the span deferred').toEqual([]);

    bounds.arm(HOME);
    vi.advanceTimersByTime(5_000);
    expect(asked, 'a fresh ask inherited the spent count').toEqual([]);
  });

  /**
   * **A fresh ask starts a spent span and its clock over.** The case above
   * re-arms mid-span, where an inherited clock reads as under `slowMs`; this
   * one re-arms after the span spent and its wall time passed, so both the
   * `spent` mark and the `spanStart` clock would re-ask the fresh read at
   * its first check - the whole-subject storm this bound exists to stop.
   */
  it('restarts a spent span and its clock on a fresh ask', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(5_000, 60_000, () => Date.now() - 500);
    stores.open(HOME);
    bounds.arm(HOME);
    vi.advanceTimersByTime(60_000);
    expect(asked, 'precondition: the span spent and asked').toEqual([HOME]);

    // A page asks again, its first check ten seconds out - past the old
    // span's wall time when it lands.
    bounds.arm(HOME, 10_000);
    vi.advanceTimersByTime(10_000);
    expect(asked, 'the fresh read inherited the spent span or its clock').toEqual([HOME]);
  });

  /**
   * **An answer clears the spent span.** A refusal is an answer: the next
   * read of that subject is a new one and may defer again, rather than
   * re-asking at its first check because a previous span was spent.
   */
  it('clears the spent span when an answer lands', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(5_000, 60_000, () => Date.now() - 500);
    stores.open(HOME);
    bounds.arm(HOME);
    vi.advanceTimersByTime(60_000);
    expect(asked, 'precondition: the span spent and asked').toEqual([HOME]);

    bounds.clearKey('home');
    bounds.arm(HOME);
    vi.advanceTimersByTime(5_000);
    expect(asked, 'a spent span survived the answer').toEqual([HOME]);
  });

  /** **A closed connection forgets every span it was measuring.** */
  it('clears the spent spans on stop', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(5_000, 60_000, () => Date.now() - 500);
    stores.open(HOME);
    bounds.arm(HOME);
    vi.advanceTimersByTime(60_000);
    expect(asked).toEqual([HOME]);

    bounds.stop();
    bounds.arm(HOME);
    vi.advanceTimersByTime(5_000);
    expect(asked, 'a stopped bound kept a spent span').toEqual([HOME]);
  });

  /**
   * **Each subject's span is its own.** One subject's deferrals must not
   * spend another's: the counters are keyed, and a shared one would re-ask a
   * fresh read at its first check on a busy link.
   */
  it('counts each subject apart', () => {
    vi.useFakeTimers();
    const other = BOARD;
    const { stores, bounds, asked } = bounded(5_000, 60_000, () => Date.now() - 500);
    stores.open(HOME);
    stores.open(other);
    bounds.arm(HOME);
    vi.advanceTimersByTime(55_000);
    // A second subject's read starts late, with its own span to spend.
    bounds.arm(other);
    vi.advanceTimersByTime(5_000);
    expect(asked, "one subject's deferrals spent another's span").toEqual([HOME]);
  });
});

describe('a read that is not answered', () => {
  /**
   * **A slow answer buys one retry, not one per cadence** (#2561). A whole
   * record on a slow link takes longer than the bound; a fixed beat then sent a
   * fresh subscribe every cadence, each answered with another whole record
   * queued behind the one already in flight. The figures are the shipping ones
   * and the clock is driven, so the claim is about the cadence itself.
   */
  it('re-asks a slow answer once at five seconds, then leaves it alone', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked, reported } = bounded();
    const store = stores.open(HOME);
    bounds.arm(HOME);

    vi.advanceTimersByTime(5_000);
    expect(asked, 'the read is owed and nothing else would ask it').toEqual([HOME]);
    expect(reported, 'a quiet first check is the ordinary lost-answer path').toEqual([]);

    // Eighteen seconds is the slowest whole-record answer measured on the
    // link behind #2561. No further check may re-ask while it travels.
    vi.advanceTimersByTime(13_000);
    expect(asked, 'a slow answer bought a second whole re-read').toEqual([HOME]);

    // The answer lands, and the read is over: nothing is owed past it.
    store.set({ fleet: [] });
    bounds.clear(HOME);
    vi.advanceTimersByTime(120_000);
    expect(asked, 'an answered read was asked for again').toEqual([HOME]);
  });

  /**
   * **A lost answer still recovers.** The first check is not the end of the
   * bound: a read nothing answers goes on being checked at the slow beat, so
   * a snapshot lost twice is not a store loading for the life of the page.
   */
  it('recovers a genuinely lost answer on the slow beat', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded();
    stores.open(HOME);
    bounds.arm(HOME);

    vi.advanceTimersByTime(5_000);
    expect(asked, 'the lost answer was not retried').toEqual([HOME]);

    vi.advanceTimersByTime(60_000);
    expect(asked, 'the read was never checked again after its first check').toEqual([HOME, HOME]);

    vi.advanceTimersByTime(60_000);
    expect(asked, 'the slow beat stopped asking').toEqual([HOME, HOME, HOME]);

    bounds.stop();
  });

  it('stops once an answer lands', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(1_000);
    const store = stores.open(HOME);
    bounds.arm(HOME);
    // The answer a snapshot is: the state leaves `loading`.
    store.set({ fleet: [] });

    vi.advanceTimersByTime(5_000);
    expect(asked, 'an answered read owes nothing').toEqual([]);
  });

  it('stops on a refusal, which is an answer', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(1_000);
    const store = stores.open(HOME);
    bounds.arm(HOME);
    store.refuse('no home here');

    vi.advanceTimersByTime(5_000);
    expect(asked).toEqual([]);
  });

  it('stops when the last reader lets the subject go', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(1_000);
    stores.open(HOME);
    bounds.arm(HOME);
    stores.close(HOME);

    vi.advanceTimersByTime(5_000);
    expect(asked, 'nothing is drawn, so nothing is asked for').toEqual([]);
  });

  it('stops for good when the connection does', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(1_000);
    stores.open(HOME);
    bounds.arm(HOME);
    bounds.stop();

    vi.advanceTimersByTime(5_000);
    expect(asked, 'a closed connection has nothing to ask on').toEqual([]);
  });

  /**
   * A read on a connection that is down has nothing to ask on: the re-ask is
   * refused, and a bound that re-armed anyway would tick forever for a
   * subject nothing can answer - every subject this page watches, every five
   * seconds, for the life of a spell with no server.
   */
  it('does not re-arm when the re-ask could not be asked', () => {
    vi.useFakeTimers();
    const stores = new Stores();
    const asked: Subject[] = [];
    const bounds = new ReadBounds(
      stores,
      (what) => {
        asked.push(what);
        return false;
      },
      1_000,
    );
    stores.open(HOME);
    bounds.arm(HOME);

    vi.advanceTimersByTime(5_000);
    expect(asked, 'the bound asked the one time it was owed').toEqual([HOME]);
  });

  it('is re-armed from scratch by a later read of the same subject', () => {
    vi.useFakeTimers();
    const { stores, bounds, asked } = bounded(1_000);
    stores.open(HOME);
    bounds.arm(HOME);
    // A second ask for the same subject replaces the deadline rather than
    // stacking one on it.
    vi.advanceTimersByTime(500);
    bounds.arm(HOME);
    vi.advanceTimersByTime(600);
    expect(asked, 'the fresh deadline is the live one').toEqual([]);
    vi.advanceTimersByTime(400);
    expect(asked, 'and it fires at its own time').toEqual([HOME]);
  });
});
