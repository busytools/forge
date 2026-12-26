/**
 * The rules a landing memory keeps, which every surface that dictates shares:
 * whose words a notice is, when it has already been placed, and how the same
 * notice handed over again differs from a take that spoke the same words.
 */

import { beforeEach, describe, expect, it, vi } from 'vitest';

import { Landing, noticeIdentity, rememberBoot } from './landing';
import type { Notice } from './wire';

// The storage the production code reads to tell its own re-hand from another
// client's. A fresh map per test keeps one test's take out of the next.
const store = new Map<string, string>();
globalThis.localStorage = {
  getItem: (key: string) => store.get(key) ?? null,
  setItem: (key: string, value: string) => void store.set(key, value),
  removeItem: (key: string) => void store.delete(key),
  clear: () => store.clear(),
  key: (index: number) => [...store.keys()][index] ?? null,
  get length() {
    return store.size;
  },
};

beforeEach(() => {
  store.clear();
});

const words: Notice = {
  kind: 'landed',
  text: 'this read is the whole input',
  truncated: false,
  generation: 1,
};
const other: Notice = { kind: 'landed', text: 'looks good', truncated: false, generation: 2 };
/** The same words, spoken into a take of their own. */
const again: Notice = {
  kind: 'landed',
  text: 'this read is the whole input',
  truncated: false,
  generation: 3,
};
const line: Notice = { kind: 'line', tone: 'bad', text: 'no input device is available' };
/** A record from a server older than the generation field. */
const older: Notice = { kind: 'landed', text: 'this read is the whole input', truncated: false };

const SEAT = 'session:Busytools/forge/orchestrator';
const ELSEWHERE = 'session:Busytools/forge/thread';

describe('a landing', () => {
  /**
   * **The arm is what a surface about to close must wait on.** A page that
   * navigates while a take's words are still in flight loses them: the
   * landing names this surface, and no other one will place it.
   */
  it('reports the arm until a notice spends it or the take is dropped', () => {
    const landing = new Landing('composer');
    expect(landing.armed, 'nothing is owed before a press').toBe(false);
    landing.arm(SEAT, null);
    expect(landing.armed, 'a press owes a landing').toBe(true);
    expect(landing.place(SEAT, words)).toBe('this read is the whole input');
    expect(landing.armed, 'the notice spent the arm').toBe(false);

    landing.arm(SEAT, words);
    landing.drop();
    expect(landing.armed, 'an abandoned take owes nothing').toBe(false);
  });

  it('places its words once, and remembers them for the cut row', () => {
    const landing = new Landing('composer');
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, words)).toBe('this read is the whole input');
    landing.placed(words);
    // The record hands the same notice over on every write.
    expect(landing.place(SEAT, words), 'the same notice is not placed twice').toBeNull();
    expect(landing.holds(words), 'and the cut row still finds the words it took').toBe(true);
  });

  /**
   * **The same words a second time are a landing of their own.** The record
   * hands a notice over on every write, so what tells a re-read from a fresh
   * take is the take's own number - not its words, which can repeat.
   */
  it('places the same words again when another take spoke them', () => {
    const landing = new Landing('composer');
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, words)).toBe('this read is the whole input');
    landing.placed(words);

    // The second take was quick: no write between its press and its landing
    // ever cleared the first notice, so the press was made under it.
    landing.arm(SEAT, words);
    expect(landing.place(SEAT, again), 'the second take lands its own words').toBe(
      'this read is the whole input',
    );
  });

  /**
   * **The previous take's notice, still on the record at the press.** Any
   * write between the press and the take's start runs the landing with that
   * notice: it is skipped, not consumed, so the arm survives to the landing it
   * belongs to - and a read re-handing the same words mid-take is skipped too.
   */
  it('skips the notice the arm was set under without spending the arm', () => {
    const landing = new Landing('composer');
    landing.arm(SEAT, words);
    expect(landing.place(SEAT, null), 'the take start clears the record').toBeNull();
    expect(landing.place(SEAT, words), 'the notice it was set under places nothing').toBeNull();
    expect(landing.place(SEAT, words), 'however many times it is handed over').toBeNull();
    expect(landing.place(SEAT, other), "and the take's own landing still places").toBe(
      'looks good',
    );

    // A read can re-hand the seat's unsent words mid-take as carried: they are
    // still the notice the arm was set under, and place nothing.
    const carried: Notice = {
      kind: 'landed',
      text: 'old unsent',
      truncated: false,
      generation: 1,
      carried: true,
    };
    const spoken: Notice = {
      kind: 'landed',
      text: 'new spoken',
      truncated: false,
      generation: 2,
    };
    const midTake = new Landing('composer');
    midTake.arm(SEAT, carried);
    expect(midTake.place(SEAT, null), 'the take start clears the record').toBeNull();
    expect(midTake.place(SEAT, carried), 'a read re-handing them places nothing').toBeNull();
    expect(midTake.place(SEAT, spoken), "and the take's own landing still places").toBe(
      'new spoken',
    );
  });

  it("is not this page's when no take of its own is behind it", () => {
    const landing = new Landing('composer');
    expect(landing.place(SEAT, words)).toBeNull();
    expect(landing.holds(words), 'and it holds none of the words').toBe(false);
  });

  /**
   * **A bare value from the last build belongs to the run it was written
   * under.** That build wiped bare takes whenever the run changed, so a bare
   * value still present when this page loads is the run the boot key named
   * then. A server restart while the page was closed leaves a stale value,
   * and adopting it under the new run would let that run's reused generation
   * place another client's words here for a release.
   */
  it('refuses a bare previous-build value when the run changed while the page was closed', async () => {
    const older: Notice = {
      kind: 'landed',
      text: 'older words',
      truncated: false,
      generation: 5,
      carried: true,
    };
    localStorage.setItem('forge.dictate.boot', 'run-a');
    localStorage.setItem(`forge.dictate.take.${SEAT}`, '5');
    vi.resetModules();
    const fresh = await import('./landing');
    // The home answer of this page names a new server run.
    localStorage.setItem('forge.dictate.boot', 'run-b');
    const landing = new fresh.Landing('composer');
    expect(
      landing.place(SEAT, older),
      'a bare value written under another run was adopted',
    ).toBeNull();
    expect(
      globalThis.localStorage?.getItem(`forge.dictate.take.${SEAT}`),
      'the refused bare value is removed',
    ).toBeNull();

    // A second load under the new run: the refused value is gone, so the
    // fresh run cannot adopt the stale bare value as its own.
    vi.resetModules();
    const again = await import('./landing');
    const own = new again.Landing('composer');
    expect(own.place(SEAT, older), 'a stale bare value was adopted by the next load').toBeNull();
  });

  /**
   * **The seat's carried words are any page's to place** (#1360). A landing
   * nobody has sent is re-handed by the record with `carried`, so a page that
   * reloaded between the landing and the send places the same words it would
   * have placed live - once, by identity, like any other landing.
   */
  it("places the seat's carried words without an arm of its own", () => {
    // A reloaded page still holds the landed proof its landing wrote: the
    // seed stands in for the write a prior page's placed take left behind.
    // The empty run tag is the one this fresh store reads until a boot id
    // arrives.
    globalThis.localStorage?.setItem(`forge.dictate.take.${SEAT}`, ':1');
    const carried: Notice = {
      kind: 'landed',
      text: 'this read is the whole input',
      truncated: false,
      generation: 1,
      carried: true,
    };
    const landing = new Landing('composer');
    expect(
      landing.place(SEAT, carried),
      "a reloaded page never armed, and the seat's unsent words are still its to place",
    ).toBe('this read is the whole input');
    landing.placed(carried);
    expect(
      landing.place(SEAT, carried),
      'and the re-hand places once, like any landing',
    ).toBeNull();
    expect(landing.holds(carried), 'the cut row still finds the words it took').toBe(true);
  });

  /**
   * **A carried notice from another client places nothing.** The record
   * re-hands the seat's landed words to every reader, so without this check a
   * web dictation lands in the desktop's composer as well. The generation this
   * client last dictated on the seat is what tells its own re-hand from
   * another client's - including a second client that has never dictated on
   * the seat at all.
   */
  it('places nothing for a carried notice another client dictated', () => {
    const cases: { name: string; stored: string | null; notice: Notice }[] = [
      {
        // This client's last take was generation 1; the re-handed notice is 2.
        name: "another client's carried words are not this page's to place",
        stored: ':1',
        notice: {
          kind: 'landed',
          text: 'spoken on the web',
          truncated: false,
          generation: 2,
          carried: true,
        },
      },
      {
        name: 'a seat this client never dictated on has no generation to match',
        stored: null,
        notice: {
          kind: 'landed',
          text: 'spoken on the desktop',
          truncated: false,
          generation: 4,
          carried: true,
        },
      },
    ];
    for (const { name, stored, notice } of cases) {
      if (stored === null) globalThis.localStorage?.removeItem(`forge.dictate.take.${SEAT}`);
      else globalThis.localStorage?.setItem(`forge.dictate.take.${SEAT}`, stored);
      const landing = new Landing('composer');
      expect(landing.place(SEAT, notice), name).toBeNull();
      expect(landing.holds(notice), 'and the box holds none of them').toBe(false);
    }
  });

  /**
   * **A carried notice places for a server older than the generation field.**
   * An older server cannot route per client, so its re-hand places as it
   * always did - the guard is skipped when no generation arrives.
   */
  it('places carried words a server older than the generation field re-hands', () => {
    const olderCarried: Notice = {
      kind: 'landed',
      text: 'old server words',
      truncated: false,
      carried: true,
    };
    const landing = new Landing('composer');
    expect(
      landing.place(SEAT, olderCarried),
      'the old server cannot route per client, so its re-hand places',
    ).toBe('old server words');
  });

  /**
   * **The carried record of this page's own take is its landing** (#3193).
   * The take's own end frame clears the record's take, so the landing would
   * have nothing to match its generation against - the arm is what still says
   * the words are this box's, and the surface is what says the take was this
   * page's.
   */
  it("places the carried record of this page's own take, once", () => {
    const own: Notice = {
      kind: 'landed',
      text: 'spoken on the share sheet',
      truncated: false,
      generation: 7,
      carried: true,
      surface: 'share',
    };
    const landing = new Landing('share');
    landing.arm(SEAT, null);
    // The record draws the take with no notice: the shared layer keeps the
    // generation from the draw itself, which is how every surface's arm is
    // fed (the review's shared-layer fix).
    landing.place(SEAT, null, 7);
    expect(
      landing.place(SEAT, own, null),
      'the arm and the drawn take generation prove the words are its own',
    ).toBe('spoken on the share sheet');
    landing.placed(own);
    expect(landing.place(SEAT, own, null), 'and the record re-hand places once').toBeNull();
  });

  /// **The take's own start frame is the other source of the generation**:
  /// a busy seat's record may never draw the take, so the frame's number
  /// feeds the arm directly.
  it('keeps a generation the take frame named before the record drew it', () => {
    const own: Notice = {
      kind: 'landed',
      text: 'from the frame',
      truncated: false,
      generation: 9,
      carried: true,
      surface: 'share',
    };
    const landing = new Landing('share');
    landing.arm(SEAT, null);
    landing.noteTake(SEAT, 9);
    expect(landing.place(SEAT, own, null)).toBe('from the frame');
  });

  /**
   * **A take this page began outlives the page itself.** The WebView's
   * rebuild - the phone reclaiming the app while it was away - throws the arm
   * away with the rest of the page's memory, and storage is then the only
   * proof the seat's carried words are this client's own. The start frame the
   * take's own connection received names the generation, so that is when it
   * must be kept: without it a phone that reloaded mid-transcription refuses
   * the record's re-hand of the words the reader actually spoke.
   */
  it('places its own carried landing after a reload threw the arm away', () => {
    const before = new Landing('composer');
    before.arm(SEAT, null);
    before.noteTake(SEAT, 4);

    // The page is rebuilt while transcription runs; storage is all that
    // survives into the new one.
    const after = new Landing('composer');
    const carried: Notice = {
      kind: 'landed',
      text: 'the words i spoke before the phone slept',
      truncated: false,
      generation: 4,
      carried: true,
    };
    expect(after.place(SEAT, carried), "the take was this client's own").toBe(
      'the words i spoke before the phone slept',
    );
  });

  /**
   * **A take released before its start frame arrived still leaves its
   * proof.** The socket is down at the press, so the queued stop goes out
   * with the start and the page is already released when the start frame
   * lands - `noteTake` never runs. The record still draws the take, and that
   * draw is this connection's own (take frames route to the initiator), so a
   * page rebuilt before the landing can prove the carried words.
   */
  it('keeps the proof from a record draw whose start frame never arrived', () => {
    const page = new Landing('composer');
    page.arm(SEAT, null);
    page.place(SEAT, null, 7);

    const rebuilt = new Landing('composer');
    const carried: Notice = {
      kind: 'landed',
      text: 'the words spoken while the socket was down',
      truncated: false,
      generation: 7,
      carried: true,
    };
    expect(rebuilt.place(SEAT, carried), 'the record draw left no stored proof').toBe(
      'the words spoken while the socket was down',
    );
  });

  /**
   * **A later take's proof survives an earlier landing being placed.** A
   * rebuilt page that places take 5's carried words runs the seed for take 5;
   * that write must not clear take 6's in-flight proof, or take 6's own
   * carried re-hand is refused.
   */
  it("keeps a later take's proof when an earlier landing places", () => {
    const page = new Landing('composer');
    page.arm(SEAT, null);
    page.noteTake(SEAT, 5);
    const five: Notice = { kind: 'landed', text: 'five', truncated: false, generation: 5 };
    expect(page.place(SEAT, five)).toBe('five');
    page.placed(five);

    // The reader dictates take 6 over those words; it has not landed.
    page.arm(SEAT, five);
    page.noteTake(SEAT, 6);

    const rebuilt = new Landing('composer');
    expect(
      rebuilt.place(SEAT, { ...five, carried: true }),
      'the later take that never landed displaced the earlier landing',
    ).toBe('five');
    const six: Notice = {
      kind: 'landed',
      text: 'six',
      truncated: false,
      generation: 6,
      carried: true,
    };
    expect(rebuilt.place(SEAT, six), "the earlier placement cleared the later take's proof").toBe(
      'six',
    );
  });

  /// **An arm kept across a restart cannot prove another run's take**: the
  /// arm's generation is its run's own, as every stored proof is.
  it('does not prove an armed take from another run', () => {
    rememberBoot('run-a');
    const page = new Landing('composer');
    page.arm(SEAT, null);
    page.noteTake(SEAT, 7);
    rememberBoot('run-b');
    const carried: Notice = {
      kind: 'landed',
      text: 'another run',
      truncated: false,
      generation: 7,
      carried: true,
      surface: 'composer',
    };
    expect(page.place(SEAT, carried), 'the arm proved a take from the last run').toBeNull();
  });

  /**
   * **A take the box sent is not owed back to a later page** (row d182ae95).
   * The stored proof exists for words a page lost while they were unsent
   * (#1360); the send ends that, so a page rebuilt afterwards must refuse the
   * record's carried re-hand - however long the record holds it. The reported
   * defect: an answer that carried the take's words with more around them was
   * never spent by the core, and the proof left standing put old words in the
   * composer on the first visit after the client restarted.
   */
  it("does not place a sent take's words on the page that comes back", () => {
    const page = new Landing('composer');
    page.arm(SEAT, null);
    page.noteTake(SEAT, 5);
    const five: Notice = {
      kind: 'landed',
      text: 'the words i sent',
      truncated: false,
      generation: 5,
    };
    expect(page.place(SEAT, five), 'precondition: the take landed').toBe('the words i sent');
    page.placed(five);
    // The box sent them: a prompt, or a dock's answer that carried them.
    page.sent(SEAT, 'take:5');

    const rebuilt = new Landing('composer');
    expect(
      rebuilt.place(SEAT, { ...five, carried: true }),
      'the words were sent, so the page that came back took them again',
    ).toBeNull();
  });

  /**
   * **A send spends only the landed proof.** Sending an earlier landing's
   * words says nothing about the take being transcribed now: a phone that
   * resumes mid-take must still place that take's carried re-hand (#3345).
   */
  it("keeps a take in flight when another take's words are sent", () => {
    const page = new Landing('composer');
    page.arm(SEAT, null);
    page.noteTake(SEAT, 5);
    const five: Notice = { kind: 'landed', text: 'five', truncated: false, generation: 5 };
    expect(page.place(SEAT, five), 'precondition: take 5 landed').toBe('five');
    page.placed(five);
    // The reader begins take 6 over those words; it has not landed yet.
    page.arm(SEAT, five);
    page.noteTake(SEAT, 6);
    page.sent(SEAT, 'take:5');
    const six: Notice = { ...again, generation: 6, carried: true };
    expect(
      new Landing('composer').place(SEAT, six),
      'the send spent a take still owed to the box',
    ).toBe(six.text);
  });

  /// **A send leaves a take still in flight armed**: the arm is its own
  /// take's, and another landing's send says nothing about it.
  it('keeps the arm of a take still in flight when another landing is sent', () => {
    const landing = new Landing('composer');
    landing.arm(SEAT, null);
    landing.noteTake(SEAT, 6);
    landing.sent(SEAT, 'take:5');
    expect(landing.armed, 'a send disarmed a take still recording').toBe(true);
  });

  /// **The proof is the seat's**: a send on one seat leaves another's standing.
  it('spends only the seat the box sent from', () => {
    const page = new Landing('composer');
    page.arm(ELSEWHERE, null);
    page.noteTake(ELSEWHERE, 4);
    const four: Notice = { ...words, generation: 4 };
    expect(page.place(ELSEWHERE, four)).toBe('this read is the whole input');
    page.placed(four);
    page.sent(SEAT, 'take:4');

    expect(
      new Landing('composer').place(ELSEWHERE, { ...four, carried: true }),
      "another seat's send spent this seat's proof",
    ).toBe('this read is the whole input');
  });

  /**
   * **A send spends only the take whose words left** (row d182ae95). The seat
   * keeps one landing at a time, so a newer take's words can overwrite the
   * proof while an older take's box still holds its own - and sending the
   * older words must leave the newer, still-unsent proof standing.
   */
  it('spends only the take whose words left', () => {
    const first = new Landing('composer');
    first.arm(SEAT, null);
    first.noteTake(SEAT, 5);
    const five: Notice = { kind: 'landed', text: 'five', truncated: false, generation: 5 };
    expect(first.place(SEAT, five), 'precondition: take 5 landed').toBe('five');
    first.placed(five);

    // Take 6 lands while take 5's words are still held in an older box.
    const second = new Landing('composer');
    second.arm(SEAT, null);
    second.noteTake(SEAT, 6);
    const six: Notice = { kind: 'landed', text: 'six', truncated: false, generation: 6 };
    expect(second.place(SEAT, six), 'precondition: take 6 landed').toBe('six');

    // The reader sends take 5's words out of the box that held them.
    first.sent(SEAT, 'take:5');
    const rebuilt = new Landing('composer');
    expect(
      rebuilt.place(SEAT, { ...six, carried: true }),
      "an older send spent the newer take's still-unsent proof",
    ).toBe('six');
  });

  /// **A proof written under another server run is not this take's**: the
  /// run tag is read before anything is removed.
  it('does not spend a proof written under another run', () => {
    rememberBoot('run-a');
    const page = new Landing('composer');
    page.arm(SEAT, null);
    page.noteTake(SEAT, 5);
    const five: Notice = { kind: 'landed', text: 'five', truncated: false, generation: 5 };
    expect(page.place(SEAT, five), 'precondition: take 5 landed').toBe('five');
    page.placed(five);
    const key = `forge.dictate.take.${SEAT}`;
    expect(globalThis.localStorage?.getItem(key)).toBe('run-a:5');

    rememberBoot('run-b');
    page.sent(SEAT, 'take:5');
    expect(
      globalThis.localStorage?.getItem(key),
      "another run's proof was spent by a reused generation",
    ).toBe('run-a:5');
  });

  /// **A generation-less identity names no take**: an older server's notice
  /// text can end in a number, and it must not clear a stored proof.
  it('ignores a generation-less identity that ends in a number', () => {
    const page = new Landing('composer');
    page.arm(SEAT, null);
    page.noteTake(SEAT, 5);
    const five: Notice = { kind: 'landed', text: 'five', truncated: false, generation: 5 };
    expect(page.place(SEAT, five), 'precondition: take 5 landed').toBe('five');
    page.placed(five);

    page.sent(SEAT, 'landed:see line:5');
    expect(
      globalThis.localStorage?.getItem(`forge.dictate.take.${SEAT}`),
      "an older server's notice text was read as a take",
    ).toBe(':5');
  });

  /// **Another surface's carried record is not this arm's**: the arm stands
  /// for a take this page began, and these words are some other page's.
  it("places nothing for another surface's carried record under this arm", () => {
    const foreign: Notice = {
      kind: 'landed',
      text: 'spoken in the composer',
      truncated: false,
      generation: 7,
      carried: true,
      surface: 'composer',
    };
    const landing = new Landing('share');
    landing.arm(SEAT, null);
    landing.noteTake(SEAT, 7);
    expect(landing.place(SEAT, foreign, null)).toBeNull();
    expect(landing.armed, 'and the arm survives for the landing it is owed').toBe(true);
  });

  /// **The take's own start frame wins over a record draw** (#3221 review):
  /// the record can still be showing the previous take when the arm is set,
  /// and the frame that answers this page's own start is the current number.
  it('lets the take frame replace a generation the record drew', () => {
    const own: Notice = {
      kind: 'landed',
      text: 'the current take',
      truncated: false,
      generation: 9,
      carried: true,
      surface: 'share',
    };
    const landing = new Landing('share');
    landing.arm(SEAT, null);
    landing.place(SEAT, null, 7);
    landing.noteTake(SEAT, 9);
    expect(landing.place(SEAT, own, null)).toBe('the current take');
  });

  /// **The arm is tied to its seat and its take's generation** (#3193
  /// review): a carried record for another seat, or for another take on the
  /// same seat, is not this arm's - and the arm survives both for its own.
  it('places nothing for another seat, or another generation, under this arm', () => {
    const own: Notice = {
      kind: 'landed',
      text: 'spoken on the share sheet',
      truncated: false,
      generation: 7,
      carried: true,
      surface: 'share',
    };
    const landing = new Landing('share');
    landing.arm(SEAT, null);
    landing.noteTake(SEAT, 7);

    expect(landing.place(ELSEWHERE, own, null), "another seat is not the arm's").toBeNull();
    expect(landing.armed, 'and the arm still stands for its own seat').toBe(true);
    expect(
      landing.place(SEAT, { ...own, generation: 8 }, null),
      "another take's carried words are not this arm's",
    ).toBeNull();
    expect(landing.armed, 'and the arm still stands for its own take').toBe(true);
    expect(landing.place(SEAT, own, null)).toBe('spoken on the share sheet');
    expect(landing.armed, 'the own landing spends it').toBe(false);
  });

  /// **A stale cancelling frame cannot disarm a newer take** (#3193 review):
  /// the frame's generation is compared with the arm's, and only its own
  /// take's end drops it.
  it('drops the arm only for its own generation, seat and surface', () => {
    const own: Notice = {
      kind: 'landed',
      text: 'my words',
      truncated: false,
      generation: 7,
      carried: true,
      surface: 'share',
    };
    const landing = new Landing('share');
    landing.arm(SEAT, null);
    landing.place(SEAT, null, 7);
    landing.cancelled(SEAT, 6);
    expect(landing.armed, "another take's cancellation disarmed this one").toBe(true);
    expect(landing.place(SEAT, own, null), 'and the own landing still places').toBe('my words');

    landing.arm(SEAT, null);
    landing.place(SEAT, null, 7);
    landing.cancelled(ELSEWHERE, 7);
    expect(landing.armed, "another seat's cancellation disarmed this one").toBe(true);
    landing.cancelled(SEAT, 7);
    expect(landing.armed, 'its own cancellation left the arm standing').toBe(false);
  });

  /// **A record older than the generation field still places by the arm**:
  /// the sheet's own take cannot be told by a number it never sent.
  it('places a generation-less carried record under its own arm', () => {
    const old: Notice = {
      kind: 'landed',
      text: 'old server words',
      truncated: false,
      carried: true,
      surface: 'share',
    };
    const landing = new Landing('share');
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, old, null)).toBe('old server words');
  });

  /**
   * **The armed take's own landing is placed from the record's re-hand.**
   * A whole-record read can be taken after the landing frame and hand the
   * words back as `carried`, with the frame itself never arriving - and the
   * take's generation is what tells those words from an older re-hand
   * (#2283): the arm is spent and the words placed, rather than the arm
   * standing for ever and the words arriving late or not at all.
   */
  it("places the armed take's own carried landing and spends the arm", () => {
    const own: Notice = {
      kind: 'landed',
      text: 'new spoken',
      truncated: false,
      generation: 2,
      carried: true,
    };
    const landing = new Landing('composer');
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, own, 2), "the record's copy of this take's landing places").toBe(
      'new spoken',
    );
    expect(landing.armed, 'and the arm is spent by it').toBe(false);
  });

  /**
   * **A carried re-hand is skipped whatever the arm was set under** (#1360).
   * An intervening failed take moves `under` off the seat's unsent words, so
   * the identity rule alone would let a mid-take read place them again and
   * spend the arm - swallowing the take's own landing. The flag is the
   * discriminator, not the identity.
   */
  it('skips a carried re-hand whatever the arm was set under', () => {
    const carried: Notice = {
      kind: 'landed',
      text: 'old unsent',
      truncated: false,
      generation: 1,
      carried: true,
    };
    const line: Notice = {
      kind: 'line',
      tone: 'q',
      text: 'nothing above the floor',
      generation: 2,
    };
    const spoken: Notice = {
      kind: 'landed',
      text: 'new spoken',
      truncated: false,
      generation: 3,
    };
    const landing = new Landing('composer');
    landing.arm(SEAT, line);
    expect(
      landing.place(SEAT, carried, 3),
      "the older unsent words are not this take's, even with the take named",
    ).toBeNull();
    expect(
      landing.place(SEAT, spoken),
      "and the take's own landing still places: the arm was not spent",
    ).toBe('new spoken');
  });

  /**
   * **A landing names the surface that began it, and another surface places
   * nothing**. The record keeps the seat's words until a prompt sends
   * them, so it re-hands a review box's words to whatever page reads next;
   * without this the composer took them on its next mount.
   */
  it('places nothing for a landing another surface began', () => {
    const landing = new Landing('composer');
    const foreign: Notice = { ...words, surface: 'review' };
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, foreign), 'the review box began these words').toBeNull();
    // The arm went with the notice: the take it was set for never landed (the
    // server registered the other surface's stream), so it cannot ride the
    // next one.
    expect(landing.place(SEAT, other), "and the spent arm is not the next notice's").toBeNull();
  });

  it("places its own surface's landing, live and carried", () => {
    const live = new Landing('review');
    live.arm(SEAT, null);
    expect(live.place(SEAT, { ...words, surface: 'review' }, 1), 'live').toBe(
      'this read is the whole input',
    );
    expect(
      globalThis.localStorage?.getItem(`forge.dictate.take.${SEAT}`),
      'the live take leaves the generation a reload reads',
    ).toBe(':1');
    const carried = new Landing('review');
    expect(
      carried.place(SEAT, { ...words, surface: 'review', carried: true }),
      'and a re-hand of its own words after a reload',
    ).toBe('this read is the whole input');
  });

  /**
   * **A fold take's landing seeds the generation a reload reads** (#2896). The
   * record is written once per painted frame, so a quick take arrives as a
   * landing with no take in flight. It places via the arm, and the generation
   * it carries must be stored: without it, a reload finds nothing to match and
   * drops the words the server re-hands.
   */
  it("seeds the generation when a fold take's landing arrives with no take in flight", () => {
    const landing = new Landing('composer');
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, words), "the fold take's words place").toBe(
      'this read is the whole input',
    );
    expect(
      globalThis.localStorage?.getItem(`forge.dictate.take.${SEAT}`),
      'the landing seeds the generation a reload reads',
    ).toBe(':1');
    landing.placed(words);
    const reloaded = new Landing('composer');
    expect(
      reloaded.place(SEAT, { ...words, carried: true }),
      'so a reload after it places the re-handed words',
    ).toBe('this read is the whole input');
  });

  /**
   * **A value the previous build wrote is adopted once a run is known.** That
   * build kept a bare generation and wiped a seat's takes on every run
   * change, so a bare value that remains belongs to the run the boot key
   * names; refusing it would lose the words of a landing nobody sent across
   * the client update.
   */
  it('adopts a bare generation the previous build stored', async () => {
    rememberBoot('run-a');
    globalThis.localStorage?.setItem(`forge.dictate.take.${SEAT}`, '3');
    vi.resetModules();
    const fresh = await import('./landing');
    const carried: Notice = {
      kind: 'landed',
      text: 'the words from before the update',
      truncated: false,
      generation: 3,
      carried: true,
    };
    expect(
      new fresh.Landing('composer').place(SEAT, carried),
      'a pre-tag value was refused after the update',
    ).toBe('the words from before the update');
    expect(
      globalThis.localStorage?.getItem(`forge.dictate.take.${SEAT}`),
      'adoption tags the key with the run named at load',
    ).toBe('run-a:3');

    // Even a read that refuses its notice retags the bare value first.
    globalThis.localStorage?.setItem(`forge.dictate.take.${SEAT}`, '4');
    const other: Notice = { ...carried, generation: 5 };
    expect(
      new fresh.Landing('composer').place(SEAT, other),
      'a bare value of another take places nothing',
    ).toBeNull();
    expect(
      globalThis.localStorage?.getItem(`forge.dictate.take.${SEAT}`),
      'adoption rewrites the key with its run before matching',
    ).toBe('run-a:4');
  });

  /// **A bare value with no run heard is refused**: nothing attributes it to
  /// a run, and a restart's reused number could otherwise match it.
  it('refuses a bare generation before any run has been heard', () => {
    globalThis.localStorage?.setItem(`forge.dictate.take.${SEAT}`, '3');
    const carried: Notice = {
      kind: 'landed',
      text: 'the words',
      truncated: false,
      generation: 3,
      carried: true,
    };
    expect(new Landing('composer').place(SEAT, carried)).toBeNull();
  });

  /**
   * **A bare value loaded before any run was heard cannot be adopted.** The
   * boot key arrives with the home answer, after this module loaded: hearing
   * a run afterwards must not attribute the value to it.
   */
  it('refuses a bare generation loaded before the run was heard', async () => {
    globalThis.localStorage?.setItem(`forge.dictate.take.${SEAT}`, '3');
    vi.resetModules();
    const fresh = await import('./landing');
    fresh.rememberBoot('run-a');
    const carried: Notice = {
      kind: 'landed',
      text: 'the words',
      truncated: false,
      generation: 3,
      carried: true,
    };
    expect(
      new fresh.Landing('composer').place(SEAT, carried),
      'a bare value loaded with no run was adopted',
    ).toBeNull();
    expect(
      globalThis.localStorage?.getItem(`forge.dictate.take.${SEAT}`),
      'and the unattributable bare value is removed',
    ).toBeNull();
  });

  /**
   * **A take from another server run never places.** Generations start at 1
   * again on a restart, so a generation kept from the last run would match a
   * fresh take's number and let another client's carried words land here.
   * Every stored take carries the run it was written under, so a value from
   * another run is refused at the read - whatever order the run's boot id and
   * the writes happen to land in.
   */
  it('refuses a take stored under another server run', () => {
    rememberBoot('run-a');
    const page = new Landing('composer');
    page.arm(SEAT, null);
    page.noteTake(SEAT, 3);
    const carried: Notice = {
      kind: 'landed',
      text: 'the words of take three',
      truncated: false,
      generation: 3,
      carried: true,
    };
    expect(
      new Landing('composer').place(SEAT, carried),
      'the take this run began, on a rebuilt page',
    ).toBe('the words of take three');

    // A restart reuses generation 3 for a fresh take; this page must not
    // place it as its own.
    rememberBoot('run-b');
    expect(
      new Landing('composer').place(SEAT, { ...carried, text: 'another run, another take' }),
      "the last run's generation must not match this run's",
    ).toBeNull();
  });

  it('places only for the seat its arm was set on, and keeps that arm', () => {
    // The arm is the seat's, as a page's boxes are: a take that outlives a
    // visit elsewhere still lands on the seat it began on.
    const landing = new Landing('composer');
    landing.arm(SEAT, null);
    expect(landing.place(ELSEWHERE, other), 'another seat has no arm of its own').toBeNull();
    expect(landing.place(SEAT, words), 'and the arm is still the one it was set on').toBe(
      'this read is the whole input',
    );
  });

  it('places words only: a line about a take is not words for the box', () => {
    const landing = new Landing('composer');
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, line)).toBeNull();
    expect(landing.holds(line), 'and the line is not words this box holds').toBe(false);
    // The line was the take's outcome, so the arm went with it: the next
    // words need a take of their own.
    landing.arm(SEAT, line);
    expect(landing.place(SEAT, words)).toBe('this read is the whole input');
  });

  /**
   * **A record from a server older than the take's number.** Kind and text are
   * all the memory has then, and they cannot tell a re-read from the same
   * words spoken again: the fallback's cost, pinned so the number's job stays
   * visible.
   */
  it('falls back to kind and text where the record carries no take number', () => {
    const landing = new Landing('composer');
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, older)).toBe('this read is the whole input');
    landing.placed(older);
    expect(landing.holds(older), "the words are the box's").toBe(true);
    // A fresh arm (a second take), so the spend cannot be what refuses the
    // re-handed notice: the fallback cannot tell it from words spoken again,
    // which is the cost the take's number exists to remove.
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, { ...older }), 'the re-handed notice places nothing').toBeNull();
  });

  it('a take starting keeps the placed memory: the words are still in the box', () => {
    const landing = new Landing('composer');
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, words)).toBe('this read is the whole input');
    landing.placed(words);
    // The record's notice goes null when the next take starts, before any
    // landing - and a whole-record read can re-hand it afterwards. The words
    // have not moved, so the re-hand places nothing (#1360's duplicate).
    expect(landing.place(SEAT, null), 'a take starting places nothing').toBeNull();
    expect(landing.holds(words), 'and the memory still holds the words in the box').toBe(true);
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, words), 'the same notice re-handed places nothing').toBeNull();
    // **The same words into a new take are a new number**, which is what
    // lets the reader dictate them twice.
    landing.arm(SEAT, null);
    expect(landing.place(SEAT, again), 'so the second take lands its own words').toBe(
      'this read is the whole input',
    );
  });

  it('tells line notices by tone, text and generation', () => {
    const refused: Notice = { kind: 'line', tone: 'bad', text: 'x', generation: 0 };
    expect(noticeIdentity(refused), 'a tone was not part of the line notice identity').not.toBe(
      noticeIdentity({ kind: 'line', tone: 'q', text: 'x', generation: 0 }),
    );
    expect(noticeIdentity(refused), 'a text was not part of the line notice identity').not.toBe(
      noticeIdentity({ kind: 'line', tone: 'bad', text: 'y', generation: 0 }),
    );
    expect(
      noticeIdentity(refused),
      'a generation was not part of the line notice identity',
    ).not.toBe(noticeIdentity({ kind: 'line', tone: 'bad', text: 'x', generation: 1 }));
    expect(noticeIdentity(refused), 'a line notice shared a take notice identity').not.toBe(
      noticeIdentity({ kind: 'landed', text: 'x', truncated: false, generation: 0 }),
    );
    expect(noticeIdentity(refused), 'the same line notice was not its own identity').toBe(
      noticeIdentity({ kind: 'line', tone: 'bad', text: 'x', generation: 0 }),
    );
    expect(
      noticeIdentity({ kind: 'line', tone: 'bad', text: 'x' }),
      'an older server line notice shared the generation-zero line identity',
    ).not.toBe(noticeIdentity(refused));
  });
});
