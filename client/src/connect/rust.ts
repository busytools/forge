/**
 * The desktop's connection: the socket lives in the client's Rust half, and
 * this is the page's window onto it.
 *
 * **Why the socket moved.** A parked webview stops consuming its socket -
 * display off, the screen locked, a page never shown, all stop it - and the
 * records it was fed stop arriving. The socket and the seat records live in
 * the Rust process now, which does not park, and this file is the one seam
 * between the halves. The browser's frames ride the Rust half's socket too:
 * the desktop overlay draws them there, and the phone hands each one to this
 * page, which paints it on a canvas.
 *
 * **The page's model is unchanged.** Every frame arrives as itself over
 * `client://inbound`, and the stores, the conversation and the dock fold it
 * exactly as they folded the websocket's own stream - including a kind this
 * build has never seen, which is drawn plainly rather than dropped.
 *
 * **The heartbeat is this side's half of the catch-up.** The Rust half counts
 * frames while the page is away - a parked page's timers stop, which is the
 * signal - and on the first heartbeat back it hands the records over as the
 * message kinds this page already reads: a snapshot per subject and the
 * newest page per seat. So a spell ends with the conversation complete, not
 * merely live again.
 *
 * The web build keeps `socket.ts`: this file is chosen at `connectTo` by
 * `canHost()`, the same marker that gates the browser surface.
 */

import { invoke } from '@tauri-apps/api/core';
import { listen, type UnlistenFn } from '@tauri-apps/api/event';

import {
  MORE_TURNS,
  VAULT_ENROLMENT_CLAIM_PROTOCOL,
  seatOfSubject,
  skewOf,
  slotOf,
  subjectFromKey,
  subjectKey,
  type AskEvent,
  type BrowserInputEvent,
  type Command,
  type ServerMessage,
  type Skew,
  type Subject,
} from '../protocol';
import { dropAsks, retireFor } from '../ask-ledger';
import { playPacket } from '../browser/audio';
import { journalRefusal, journalUpdate } from '../eviction-journal';
import { observeForeground } from '../foreground';
import { cannotPaint } from '../paint';
import {
  noteAsk,
  noteSnapshot,
  noteSubscribeWritten,
  replaceAsk,
  seatLabel,
  type Ask,
} from '../perf';
import { READ_BOUND_MS, ReadBounds, SLOW_RETRY_MS } from '../read-bound';
import { refused, NOT_SENT } from '../refusals';
import { StreamGate } from '../session/stream';
import {
  ANSWERS_THROUGH_A_REPLY,
  report,
  type BrowserFrame,
  type Connection,
  type ConnectionStatus,
} from '../socket';
import { Stores, type Store } from '../stores';
import { SubjectStreams } from '../wire/apply';
import { coversHome } from '../wire/fleet';
import { settingsFrom } from '../wire/types';
import { takeSettings } from '../shell/settings-frame';
import type { ClientSettings, SessionSlot } from '../wire/types';

/**
 * How often the page sends its pulse. The Rust half treats one older than its
 * own 15 s window as a spell, and the beat also says whether the page is
 * drawing: a hidden window's timers slow to about a tick a minute, and the
 * beat says so instead of hiding it, so the shell parks the page rather than
 * reconciling a spell nobody can draw.
 */
const HEARTBEAT_MS = 5_000;

/**
 * The bound on one `client_state` read. The shell answers it from memory; a
 * read that hangs (the shell's main thread stuck) must not stall every notice
 * queued behind it for the connection's life.
 */
export const STATE_READ_BOUND_MS = 10_000;

/** A command's variant name, thrown on when the command is not one variant. */
function variantOf(command: Command): string {
  if (typeof command === 'string') return command;
  const names = Object.keys(command);
  const [only] = names;
  if (names.length !== 1 || only === undefined) {
    throw new Error(`a command is one variant, and this one has ${names.length}`);
  }
  return only;
}

/** One range ask's identity: the seat, epoch and both bounds it names. */
function rangeKey(slot: SessionSlot, epoch: string | null, from: number, to: number): string {
  return JSON.stringify([slot.org, slot.project, slot.label, epoch, from, to]);
}

/** Whether two slots name the same seat. */
function sameSeat(a: SessionSlot, b: SessionSlot): boolean {
  return a.org === b.org && a.project === b.project && a.label === b.label;
}

/** What the Rust half's `client_state` answers. */
interface DesktopState {
  status: ConnectionStatus;
  /** How many sockets have opened in the shell; absent on an older shell. */
  generation?: number;
  /**
   * Which socket task the shell is on; absent on an older shell.
   *
   * **A task reconnects in place and keeps its string subjects - the seats
   * go with the socket; a `client_connect` replaces the task**, and the new
   * one re-asks only the subjects it owns. The two look alike from a status,
   * so this is what tells them apart.
   */
  connection?: number;
  greeting: ServerMessage | null;
}

/** One `client://browser-frame` payload: a host frame, base64 pixels. */
interface ShellFrame {
  profile: number;
  tab: number;
  seq: number;
  width: number;
  height: number;
  format: number;
  key: boolean;
  page_width: number;
  page_height: number;
  bytes: string;
}

/** One `client://browser-audio` payload: interleaved i16 samples, base64. */
interface ShellAudio {
  profile: number;
  tab: number;
  seq: number;
  rate: number;
  channels: number;
  samples: string;
}

/** The frame a shell payload carries, or `null` for a shape that is not one. */
function frameOf(payload: ShellFrame): BrowserFrame | null {
  if (
    typeof payload.profile !== 'number' ||
    typeof payload.tab !== 'number' ||
    typeof payload.bytes !== 'string' ||
    typeof payload.width !== 'number' ||
    typeof payload.height !== 'number' ||
    typeof payload.page_width !== 'number' ||
    typeof payload.page_height !== 'number'
  ) {
    return null;
  }
  const binary = atob(payload.bytes);
  const bytes = new Uint8Array(binary.length);
  for (let at = 0; at < binary.length; at += 1) bytes[at] = binary.charCodeAt(at);
  return {
    profile: payload.profile,
    tab: payload.tab,
    seq: typeof payload.seq === 'number' ? payload.seq : 0,
    width: payload.width,
    height: payload.height,
    key: payload.key === true,
    page_width: payload.page_width,
    page_height: payload.page_height,
    bytes,
  };
}

/** One `client://refused` payload. */
interface DesktopRefusal {
  key: string;
  why: string;
  /**
   * The wire ask id a page-origin refusal answers. A shell-origin refusal
   * omits the key, and a value that is not a number names no ask.
   */
  ask?: number;
}

/** One `client://ask` or `client://ask_lost` payload. */
interface AskPayload {
  seat: SessionSlot;
  ask: number;
  kind: 'subscribe' | 'range';
}

/** One ask the shell reported written, as the notice fence tracks it. */
interface TrackedAsk {
  seat: SessionSlot;
  /** The connection-notice epoch the shell reported the ask under. */
  epoch: number;
  kind: 'subscribe' | 'range';
}

/** One forwarded snapshot's frame facts, as the shell half measured them. */
interface FramedPayload {
  subject: Subject;
  bytes: number;
  parse_ms: number;
  /**
   * The framed message's own kind (`snapshot`, `page`, `patch`,
   * `settled_turns`), so the perf record says what the frame was instead of
   * calling every one a snapshot (row 193d9eac). A `settled_turns` frame is
   * the turn-end push of a turn's settled rows, not a whole read. Absent from
   * a shell that predates it; the recorder then keeps the old `snapshot`
   * reading.
   */
  kind?: string;
}

/** One subscribe the shell half finished writing. */
interface WrittenPayload {
  key: string;
  declared: boolean;
  waited_ms: number;
}

/**
 * The seat a subject key names, in the perf log's own spelling (#2513).
 *
 * The shell half keys a seat as `session:org\0project\0label` and every other
 * subject as its own name; the log's seat is `org/project/label`, built by
 * `seatLabel`, so this is the one other place that spelling is derived and it
 * must agree.
 */
function seatOfKey(key: string): string | null {
  const seat = key.startsWith('session:') ? key.slice('session:'.length) : null;
  if (seat === null) return null;
  const [org, project, label] = seat.split('\u0000');
  if (org === undefined || project === undefined || label === undefined) return null;
  return seatLabel({ org, project, label });
}

class RustConnection implements Connection {
  readonly settingsOwner: object = {};
  /**
   * The shell folds every seat's record and answers a replacement itself.
   *
   * **One replacement is one read.** A REPLACES frame carries no transcript,
   * so the new occupant's state is owed one whole read - and the shell's
   * record fold is where the desktop asks it (`Bridge::acted`), because that
   * record is what a parked page is later handed. Its answer is forwarded to
   * this page as the ordinary snapshot frame, so the page's own read on the
   * same frame would be a second whole encode of the same seat
   * (`client/src/session/live.ts`).
   */
  readonly answersReplacements = true;
  private readonly stores = new Stores();
  private readonly listeners = new Set<(message: ServerMessage) => void>();
  private readonly statuses = new Set<(status: ConnectionStatus) => void>();
  /** The page's watchers of the link's inbound clock (`onHeard`). */
  private readonly heardListeners = new Set<(at: number) => void>();
  /** The page's viewers of the relayed frames: the phone's canvas. */
  private readonly frames = new Set<(frame: BrowserFrame) => void>();
  /** The page's watchers of ask lifecycle (`onAsk`). */
  private readonly askListeners = new Set<(event: AskEvent) => void>();
  private stops: UnlistenFn[] = [];
  private beat: ReturnType<typeof setInterval> | null = null;
  /**
   * The shell said the app is foreground again, and no hide has been reported
   * since.
   *
   * **The phone's own reading of visibility is not to be trusted on return**:
   * a locked Android window reports no focus and may report no visibility
   * change, so the document may still read hidden after a resume. The shell's
   * `client://foreground` is that resume, and the intervals keep saying
   * visible until a visibility change says hidden again - a hidden signal the
   * phone never sends leaves the pre-fix behaviour, never a page parked for
   * good.
   */
  private resumed = false;
  private state: ConnectionStatus = 'connecting';
  /**
   * When the link last delivered, for the page's silence line and for the
   * read bound's late-versus-lost test.
   *
   * **Stamped here because the shell owns the socket.** The shell's own
   * status is all a page normally knows, and a shell task whose loop has
   * stopped reporting sends no status at all; what arrived through the shell
   * is the only evidence left. **Five events carry it**: the JSON frames on
   * `client://inbound`, the browser's and terminal's binary frames, which the
   * shell forwards on events of their own, the shell's own liveness beat on
   * `client://alive`, and its byte-progress report on `client://progress` -
   * the last inside the read bound's window, because a frame still crossing
   * delivers no JSON frame yet.
   */
  private heardAt: number | null = null;

  /**
   * Stamp the link and tell its watchers, which is what makes the stamp
   * observable to a page rather than a value it has to poll.
   */
  private markHeard(at: number): void {
    this.heardAt = at;
    for (const fn of this.heardListeners) {
      try {
        fn(at);
      } catch (why) {
        report('a heard listener threw', why);
      }
    }
  }
  /**
   * The shell's own id for this connection, from `client_connect`.
   *
   * **`close` names it**, because this page dials the next address before it
   * gives the connection it replaced back: by then the shell holds the new
   * socket, and a close that named no connection would shut that one.
   */
  private socket: number | null = null;
  /** The page gave this connection up before its dial answered. */
  private closing = false;
  private heldSettings: ClientSettings | null = null;
  private heldSkew: Skew | null = null;
  private heldProtocol: number | null = null;
  private greeted: string | null = null;
  /**
   * The seat this client has on screen, re-sent on every reconnect.
   *
   * The server's showing is per connection, and a drop ends it; `null` is
   * "nothing of mine is on screen" rather than "not attached".
   */
  private shown: SessionSlot | null = null;
  /** The enrolment this connection claimed, re-sent on every reconnect. */
  private claimedEnrolment: { enrolment: string; purpose: string } | null = null;
  /**
   * The shell's socket generation this page last saw at an `open`, and
   * whether a status transition has been watched since.
   *
   * **A generation, not a greeting.** The shell delivers the first socket's
   * greeting twice (once on `client_state`, once as a frame) and two
   * reconnects to one server carry the same greeting value, so a greeting
   * count cannot tell a socket this page saw from one it slept through.
   * The shell counts the sockets themselves; a RISING number while this
   * page still believes the connection open is a reconnect it missed, and
   * `transition` records a drop the page really watched, so a visible
   * reconnect does not fire the pair a second time.
   */
  private generation: number | null = null;
  private transition = false;
  /**
   * Sends whose shell invoke has not answered yet.
   *
   * **A dead link settles them; it never waits for the writer's own timeout.**
   * The shell answers a write once the frame is on the wire, so an invoke
   * still open when the status leaves `open` is a frame that had not crossed -
   * and a promise left hanging there is a message saying `sending` for as long
   * as the page is up. Each entry rejects with the one reason a reader needs;
   * the row that owns it keeps the words and offers a retry.
   */
  private crossing = new Set<(why: string) => void>();
  /**
   * The shell's socket task this page last saw, from `client_state`.
   *
   * **A retried task and a replaced one are different connections to a page.**
   * The shell's own retry keeps its string subjects and drops every seat with
   * the socket that carried it, so the page is the one that re-attaches the
   * seat on screen; a `client_connect` replaces the task outright. This is
   * what a replacement is recognised by (#3002).
   */
  private connection: number | null = null;
  /**
   * How many `client://connection` notices the page has taken, and every ask
   * mark the shell reported, mirrored so a notice can drop only marks from
   * before it.
   *
   * **A notice is a boundary in the shell's ask events.** The shell emits
   * `client://connection` when a socket opens, drops or is replaced, and on
   * each greeting it receives. An ask reported before a notice names a wire
   * ask the arriving socket will never answer; one reported after it names
   * the arriving socket's own ask. The gate's mark list is private, so this
   * mirrors it (sent in, answers and losses out) and a state read that
   * confirms a socket change drops the marks the shell reported earlier.
   */
  private connectionEpoch = 0;
  private readonly sentAsks = new Map<number, TrackedAsk>();
  /**
   * The range asks in flight, keyed by the seat, epoch and bounds asked, with
   * the wire ask id each went out under once the shell reports it.
   *
   * **One range, one frame.** The ordering gate and the seat store can both
   * ask for the identical stretch on the same answer; a second request rides
   * the frame already out instead of invoking the shell again. The shell
   * mints the ask id asynchronously and reports it on `client://ask`, so the
   * entry holds `null` until that event arrives. An entry leaves when its
   * answer or refusal lands, its ask is reported lost, the shell declines or
   * fails the invoke, and with the connection that carried it.
   */
  private readonly rangeAsks = new Map<string, { seat: SessionSlot; ask: number | null }>();
  /**
   * Ask ids already reported lost to the page's ask listeners.
   *
   * **One loss, one event.** A connection-notice fence and the shell's own
   * `ask_lost` can both report the same ask; a second lost event would reach
   * the seat store's lost handler twice, where an ask already gone could
   * clear a fresh waiting ask. Ask ids are unique per connection, so the set
   * is cleared only when the connection closes.
   */
  private readonly lostAsks = new Set<number>();
  /**
   * Set when a notice cleared the gate's marks before its state read, so a
   * following notice with no state change behind it - the greeting notice -
   * does not clear the fresh marks reported in between.
   */
  private clearedOnNotice = false;
  /** The connection state read in flight, if one is; the next waits behind it. */
  private moving: Promise<void> | null = null;
  /**
   * The subjects the shell has taken a subscription for, by key, with the
   * declaration each was last asked with.
   *
   * **The page's own account of what the shell will carry** (#3002). An entry
   * goes on when the shell takes the command and comes off when the page gives
   * the subject back, when the command never reached the shell, when the
   * connection closes, and when a socket drop takes the seats with it - the
   * shell keeps only its string subjects across a retry, so a seat entry that
   * outlived the socket would say the shell carries an ask nothing will send.
   * A string entry does survive a drop: the shell's own retry re-asks it.
   */
  private readonly held = new Map<string, { seat: boolean; answering: boolean; review: boolean }>();
  /**
   * Asks made before the dial answered, waiting for the id it answers with.
   *
   * **No ask may name a placeholder instance.** The shell drops an ask
   * stamped with anything but the live connection, and the greeting can open
   * the page before `client_connect`'s answer is processed - the Connection
   * event and the invoke response race - which is exactly when the drawing
   * effects subscribe the home and the board. An ask made in that window
   * waits here and goes out with the id the moment it lands; one a later
   * unsubscribe or release undoes never goes out at all.
   */
  private readonly beforeDial: {
    key: string;
    command: 'client_subscribe' | 'client_relist' | 'client_unsubscribe' | 'client_release';
    what: Subject;
    send: () => void;
  }[] = [];
  /**
   * The bound on a subscription's first read: a subject still loading when
   * it runs out is asked again through `client_refresh`, so a snapshot lost
   * between the server and the page is not a wait with nothing behind it.
   */
  private readonly bounds: ReadBounds;

  /**
   * The whole-read and patch rule this transport shares with the web's:
   * see `wire/apply.ts`. The shell forwards patch frames like every other
   * frame, so the page places them here exactly as a browser places the
   * socket's.
   */
  private readonly streams = new SubjectStreams({
    store: (subject) => this.stores.get(subject),
    refresh: (subject, options) => this.refresh(subject, options),
    report,
  });

  /** The bound this connection arms its reads with. */
  private readonly boundMs: number;

  constructor(url: string, boundMs: number = READ_BOUND_MS) {
    this.boundMs = boundMs;
    this.bounds = new ReadBounds(
      this.stores,
      (what) => this.refreshHeld(what),
      boundMs,
      SLOW_RETRY_MS,
      () => this.heardAt,
      (why) => report('a read deferred past its span; asking it again', why),
    );
    void this.begin(url);
  }

  /** One bound re-ask: no scope on the invoke. */
  private refreshHeld(what: Subject): boolean {
    if (this.state !== 'open') return false;
    // **The bound's retry is its own ask** (#aa9ff6bf): without this the
    // seat's original `open`/`reread` stayed outstanding and the retry's
    // answer was logged under the wrong reason. The shell refreshes by
    // unsubscribing first, so it replaces that read; its ask events report
    // the new ask and the released one by their wire ask ids.
    const key = subjectKey(what);
    replaceAsk(key, 'refresh');
    this.bounds.arm(what, this.boundMs);
    void invoke('client_refresh', { what, instance: this.socket }).then(
      (issued: unknown) => {
        if (issued === false) {
          // **A refresh the shell did not issue is no read at all** - it
          // declines one for a stale instance, an unkeyable subject or a
          // connection with no socket: nothing is coming, so the retry stops
          // here rather than re-arming on a beat for the connection's life.
          // An older shell answers no boolean, which keeps today's behaviour.
          this.bounds.clearKey(key);
          report(
            'the shell declined the refresh (stale instance, unkeyable subject, or no socket)',
            what,
          );
        }
      },
      (why: unknown) => {
        report('a refresh could not reach the shell', why);
      },
    );
    return true;
  }

  private async begin(url: string): Promise<void> {
    // Listeners first: the greeting arrives as fast as the Rust half dials,
    // and a connection that subscribed after asking could miss it.
    this.stops.push(await listen('client://connection', () => this.connectionNotice()));
    this.stops.push(
      await listen('client://inbound', (event) => {
        // The page's own silence clock: this is the seam every JSON frame
        // crosses, so it is where "last heard" is stamped.
        this.markHeard(Date.now());
        this.heard(event.payload as ServerMessage);
      }),
    );
    // **The terminal's bytes are inbound too**, and they never reach
    // `client://inbound`: the shell emits them on their own event, which the
    // terminal surface listens to directly. A stamp-only listener is the
    // connection's half of that evidence; a session drawing a busy terminal
    // must not be called quiet. Two listeners on one event is how Tauri's
    // event API is meant to be used.
    this.stops.push(await listen('client://terminal-frame', () => this.markHeard(Date.now())));
    // **The shell's own liveness beat.** An idle link carries no frames at
    // all - the server's WebSocket control pings are bytes the shell reads
    // and drops - so this is the only word the page gets, and without it a
    // perfectly healthy link would be drawn as quiet.
    this.stops.push(await listen('client://alive', () => this.markHeard(Date.now())));
    // **Bytes in flight are the link delivering too.** The shell reports
    // them on its own cadence, inside the read bound: a frame still crossing
    // stamps nothing the page can see yet, and a read waiting behind it must
    // not be presumed lost.
    this.stops.push(await listen('client://progress', () => this.markHeard(Date.now())));
    // **The shell half's own facts (#2513).** A snapshot's raw length and the
    // shell's parse travel beside the frame; a subscribe's write time is
    // reported when the frame is on the wire, not when the page asked.
    this.stops.push(
      await listen<FramedPayload>('client://framed', (event) => {
        const { subject, bytes, parse_ms: parseMs, kind } = event.payload;
        // **The shell's hand-offs carry parse_ms 0.0 by construction**: the
        // stored record is already text, so only a frame it forwarded from
        // the wire paid a parse (#aa9ff6bf). **And the frame says what it
        // is**: a page answer, a patch and the turn-end `settled_turns` push
        // are not whole reads (row 193d9eac).
        noteSnapshot(
          subject,
          bytes,
          parseMs,
          parseMs === 0 ? 'handoff' : 'wire',
          kind ?? 'snapshot',
        );
      }),
    );
    this.stops.push(
      await listen<WrittenPayload>('client://written', (event) => {
        const { key, declared, waited_ms: waitedMs } = event.payload;
        noteSubscribeWritten(seatOfKey(key), key, declared, waitedMs);
      }),
    );
    this.stops.push(
      await listen<DesktopRefusal>('client://refused', (event) => this.refuse(event.payload)),
    );
    // **The shell's ask ledger, reported as its wire frames are written and
    // cancelled.** The page's marks are created at the true send time,
    // keyed by the wire ask id, rather than at the invoke that asked the
    // shell to write.
    this.stops.push(
      await listen<AskPayload>('client://ask', (event) => this.askEvent(event.payload, 'sent')),
    );
    this.stops.push(
      await listen<AskPayload>('client://ask_lost', (event) =>
        this.askEvent(event.payload, 'lost'),
      ),
    );
    // **The phone's frames arrive here**: a platform with no native overlay
    // is handed each relayed frame as base64 and this page's canvas draws it
    // (the desktop's overlay draws its own and this listener never fires).
    this.stops.push(
      await listen<ShellFrame>('client://browser-frame', (event) => {
        // A browser frame is inbound even when this page draws none of it:
        // the stamp is the link's, before the payload is narrowed.
        this.markHeard(Date.now());
        const frame = frameOf(event.payload);
        if (frame === null) return;
        for (const fn of this.frames) fn(frame);
      }),
    );
    // **The phone hears the page here.** The shell hands every audio packet
    // over; the desktop plays its own and never emits these.
    this.stops.push(
      await listen<ShellAudio>('client://browser-audio', (event) => {
        const packet = event.payload;
        if (typeof packet?.samples !== 'string') return;
        playPacket(packet.samples, packet.rate, packet.channels);
      }),
    );
    // **Narrowed once at the invoke boundary**, as every wire value is: a
    // shell that answered something else leaves this connection with no id,
    // and a close with no id is not sent.
    //
    // **The dial is the first ask, so every ask after it can name the page
    // instance that makes it.** `client_connect` answers with the id the
    // shell stamps its reader bookkeeping with, and a subscribe sent before
    // that answer names no live instance, so the shell drops it (see `ask`).
    let opened: unknown;
    try {
      opened = await invoke('client_connect', { url });
    } catch (why: unknown) {
      // **A dial that never answered carries nothing it held.** Every queued
      // ask is a store whose read is never coming; each is told the way a
      // rejected ask tells its subject, the queue goes, and the connection
      // ends closed rather than leaving the page waiting on an id that will
      // never exist.
      this.failBeforeDial(why);
      this.move('closed');
      this.end();
      return;
    }
    this.socket = typeof opened === 'number' ? opened : null;
    if (this.closing) {
      // A connection given up before its dial answered: it was never drawn,
      // so it is closed here rather than left retrying behind the page.
      this.end();
      return;
    }
    // **The asks made while the dial was in flight go out now**, before the
    // connection's own subscribe: the page opened on the greeting and likely
    // asked for the home and the board already, and every one of them needs
    // the id this answer just brought.
    this.flushBeforeDial();
    // **The dictate subscription is part of opening, not of the first press.**
    // The server emits `dictate_started` the moment a take begins, so a
    // subscription racing that press would miss the frame. It is a string
    // subject, so the shell keeps it across its own retries and re-asks it on
    // every reconnect; its answer is an empty snapshot.
    this.subscribe('dictate');
    this.beat = setInterval(() => this.beatOnce(), HEARTBEAT_MS);
    // **The phone's resume is what a visible beat is read from.** A locked
    // Android window reports no focus and may report no visibility change
    // either (`../foreground.ts`), so the shell's own resume is the evidence
    // that the page is back; the interval keeps saying visible until a
    // visibility change says hidden, and the first beat that carries it is
    // the one the shell reconciles a spell on.
    const stopResume = observeForeground('the page resume', () => {
      this.resumed = true;
    });
    if (stopResume !== null) this.stops.push(stopResume);
    const hid = (): void => {
      if (cannotPaint()) this.resumed = false;
    };
    document.addEventListener('visibilitychange', hid);
    this.stops.push(() => document.removeEventListener('visibilitychange', hid));
    await this.scheduleStateMoved(this.connectionEpoch);
  }

  /**
   * One `client://connection` notice from the shell.
   *
   * **The notice is a boundary in the shell's ask events.** The shell emits
   * it on every socket status move, on `client_connect`, and on each greeting
   * it receives. The gate's marks the shell reported before the notice belong
   * to the socket that is going away; those reported after it belong to the
   * socket arriving. While the page is not open the gate's marks and
   * range-ask entries are dropped here, synchronously, before the state read
   * is awaited; the state read then confirms which notices were real socket
   * changes and drops the earlier marks for the rest. **Every ask the fence
   * drops is reported lost to the ask listeners too**, so the seat store
   * drops the same marks (`session/live.ts`); reported around a brief open
   * while the page stays connecting, a mark would otherwise outlive the
   * socket and block the seat's latched reads.
   */
  private connectionNotice(): void {
    this.connectionEpoch += 1;
    const epoch = this.connectionEpoch;
    if (this.state !== 'open' && !this.clearedOnNotice) {
      this.clearedOnNotice = true;
      this.gate.asksLost();
      for (const [ask, mark] of [...this.sentAsks]) {
        this.sentAsks.delete(ask);
        this.reportAskLost(mark.seat, ask, mark.kind);
      }
    }
    void this.scheduleStateMoved(epoch);
  }

  /**
   * One state read after another, in the order their notices were taken.
   *
   * **The chain never rejects.** A failed read is reported to the reader and
   * settles its link in the chain, so the next notice still reads state and
   * moves the status; a rejected promise left on the chain would make every
   * notice behind it skip its read.
   */
  private scheduleStateMoved(epoch: number): Promise<void> {
    const run = (): Promise<void> => this.stateMoved(epoch);
    const next = this.moving === null ? run() : this.moving.then(run, run);
    const settled = next.then(
      () => undefined,
      (why: unknown) => {
        report('a connection state read failed', why);
      },
    );
    this.moving = settled;
    void settled.then(() => {
      if (this.moving === settled) this.moving = null;
    });
    return settled;
  }

  /**
   * Read the shell's connection state, bounded: a hung `invoke` rejects at
   * the bound rather than stalling every notice behind it. The timer is
   * cleared when the read settles either way.
   */
  private readState(): Promise<DesktopState> {
    return new Promise<DesktopState>((resolve, reject) => {
      const timer = setTimeout(() => {
        reject(new Error(`the shell answered no client_state within ${STATE_READ_BOUND_MS} ms`));
      }, STATE_READ_BOUND_MS);
      void invoke<DesktopState>('client_state').then(
        (state) => {
          clearTimeout(timer);
          resolve(state);
        },
        (why: unknown) => {
          clearTimeout(timer);
          reject(why instanceof Error ? why : new Error(String(why)));
        },
      );
    });
  }

  /**
   * Take the tracked asks the shell reported before `epoch` out of the map,
   * returning them so the caller reports their loss around the status move:
   * before the `open` move, and after the non-open move (which clears the
   * seat store's marks first).
   */
  private dropStaleAsks(epoch: number): { ask: number; mark: TrackedAsk }[] {
    const dropped: { ask: number; mark: TrackedAsk }[] = [];
    for (const [ask, mark] of [...this.sentAsks]) {
      if (mark.epoch >= epoch) continue;
      this.sentAsks.delete(ask);
      dropped.push({ ask, mark });
    }
    return dropped;
  }

  /** Report one ask lost to the gate and the ask listeners, at most once. */
  private reportAskLost(seat: SessionSlot, ask: number, kind: 'subscribe' | 'range'): void {
    this.gate.askLost(seat, ask);
    if (this.lostAsks.has(ask)) return;
    this.lostAsks.add(ask);
    this.emitAsk({ seat, ask, kind, state: 'lost' });
  }

  /** Forget the tracked marks of a seat this connection let go. */
  private forgetSeatAsks(seat: SessionSlot): void {
    for (const [ask, mark] of [...this.sentAsks]) {
      if (
        mark.seat.org === seat.org &&
        mark.seat.project === seat.project &&
        mark.seat.label === seat.label
      ) {
        this.sentAsks.delete(ask);
      }
    }
  }

  /**
   * One heartbeat: the page's pulse, carrying whether it is drawing.
   *
   * **A hidden page says so.** The shell answers a spell by handing the drawn
   * seat its whole record, and a hidden window's throttled timer makes every
   * beat look like one - 23 MB re-sent and re-parsed while nobody draws it
   * (2026-11-27, 21:21, from system-monitor). The shell leaves a hidden page
   * parked and reconciles the first beat that finds it visible again.
   */
  private beatOnce(): void {
    this.sendBeat({ visible: !cannotPaint() || this.resumed });
  }

  private sendBeat(payload: { visible: boolean }): void {
    void invoke('client_heartbeat', payload).catch((why: unknown) => {
      // The shell is gone or restarting; the next tick tries again, and the
      // connection's own events say where it is.
      report('the heartbeat could not reach the shell', why);
    });
  }

  private async stateMoved(epoch: number): Promise<void> {
    try {
      const state = await this.readState();
      // The greeting is read by value: two reads of one greeting are two
      // objects, and the surfaces draw the skew notice off the message itself.
      const greeting = state.greeting === null ? null : JSON.stringify(state.greeting);
      if (greeting !== null && greeting !== this.greeted && state.greeting !== null) {
        this.greeted = greeting;
        this.heard(state.greeting);
      }
      const generation = typeof state.generation === 'number' ? state.generation : null;
      // **A replaced socket task is a new connection to this page.** The
      // shell's own retry keeps its string subjects and drops the seats with
      // the socket, and the drop branch in `move` ends the page's seat wants
      // for that path; a `client_connect` replaces the task outright, so its
      // seats go here even when no status move follows. A `connecting` is
      // moved so the pair reaches the seat even when the replacement is
      // already open - a repeated `open` is a no-op and nothing else would
      // wake the page's own re-attach (#3002). Recording the generation first
      // keeps the branch below from pairing too.
      const connection = typeof state.connection === 'number' ? state.connection : null;
      const replaced =
        connection !== null && this.connection !== null && connection !== this.connection;
      if (connection !== null) this.connection = connection;
      // **Did this notice mean the socket changed?** The shell emits the same
      // notice for a greeting, which changes nothing here; only a real change
      // drops the marks the shell reported before the notice, leaving the
      // marks reported after it standing.
      const changed =
        replaced ||
        state.status !== this.state ||
        (state.status === 'open' &&
          generation !== null &&
          this.generation !== null &&
          generation > this.generation);
      const dropped = changed ? this.dropStaleAsks(epoch) : [];
      const reportDropped = (): void => {
        for (const { ask, mark } of dropped.splice(0)) {
          this.reportAskLost(mark.seat, ask, mark.kind);
        }
      };
      if (replaced) {
        this.loseSeatWants();
        if (generation !== null) this.generation = generation;
        this.transition = false;
        this.move('connecting');
      }
      if (state.status === 'open' && generation !== null) {
        const known = this.generation;
        if (known === null) {
          // The first connect: nothing to compare against.
          this.generation = generation;
          this.transition = false;
        } else if (generation > known) {
          // **A socket this page never saw open.** A drop the page watched
          // fires `connecting` through its own notice, which is what
          // `transition` records; if none arrived, the webview slept across
          // the whole drop and must run the pair itself, exactly once -
          // recording the generation first makes a second queued notice of
          // the same socket a no-op.
          const missed = !this.transition;
          this.generation = generation;
          if (missed) {
            this.move('connecting');
            reportDropped();
            this.move('open');
          }
          // **Cleared AFTER the pair.** The synthesized `connecting` sets
          // `transition` as a real one would, and leaving it set would make the
          // NEXT missed reconnect read as watched: the page would record the
          // new generation and never drop its seat wants, relist or re-send
          // Showing.
          this.transition = false;
        }
      }
      if (state.status === 'open') {
        // **Report the dropped marks while the seat store is not waiting on
        // the arriving socket.** A move to `open` starts the seat's new ask;
        // a lost event after it could clear that fresh wait. The connecting
        // move above, where the pair runs, already cleared the store's marks.
        reportDropped();
        this.move(state.status);
      } else {
        // **Report them after the non-open move.** That move is what clears
        // the seat store's marks; reported before it, the lost handler would
        // serve a latched want onto the connection that is leaving.
        this.move(state.status);
        reportDropped();
      }
      // **The replacement's pair is delivered once `open` is on the page.** The
      // forced `connecting` set `transition`; leaving it set would make the
      // NEXT slept-through reconnect read as watched and skip its own pair.
      if (replaced && state.status === 'open') this.transition = false;
    } finally {
      this.clearedOnNotice = false;
    }
  }

  private move(next: ConnectionStatus): void {
    if (this.state === next) return;
    this.state = next;
    // **A transition this page really watched.** A drop is the only status
    // move into a non-open state, and it is what tells a socket change the
    // page saw from one it slept through; `stateMoved` clears it once the
    // generation it belongs to is recorded.
    if (next !== 'open') {
      // A dropped socket takes every ask answer with it, so the ledger's
      // pending asks go with the link they were sent on.
      dropAsks(this);
      this.transition = true;
      // **A connection's greeting dies with it.** The claim is a v40 message
      // decided by the greeting, so a reconnect must re-hold rather than
      // inherit the dead socket's version.
      this.heldProtocol = null;
      // **A link that went down settles every send still crossing it.** The
      // refusal is the same one a throw makes, so the row it belongs to keeps
      // its words with the reason and a retry - never a `sending` card that
      // outlives the connection it was waiting on.
      for (const refuse of [...this.crossing]) refuse('the connection is down');
      this.crossing.clear();
      // No answer to an outstanding ask can arrive on a link that left open:
      // the connection notice's epoch fence drops every mark reported before
      // the change and reports it lost to the seat store too (connectionNotice
      // clears them while the page is not open, stateMoved drops the earlier
      // epochs for a change it confirms), so an ask reported after the notice
      // keeps its mark.
      // **The drop took the seat subscriptions with it.** The shell's retry
      // keeps only the string subjects (`socket.rs` retains them and lets
      // every seat go with the socket that carried it), and the page is what
      // re-attaches the seat on screen - so these wants end here, exactly as
      // `socket.ts`'s `dropped` ends them on the web. Left standing, `holds`
      // would answer true for a seat nothing will ask again, and the shown
      // seat would never re-subscribe (#3002).
      this.loseSeatWants();
      // A range ask in flight went with the socket that carried it.
      this.rangeAsks.clear();
    }
    // A closed connection's holds die with it: the reconnect's answer is the
    // whole record, and the numbers start wherever it says.
    if (next === 'closed') {
      this.gate.reset();
      this.sentAsks.clear();
      this.lostAsks.clear();
      this.bounds.stop();
    }
    // **A connection that opens after a bound fired owes its loading subjects
    // a fresh deadline**: the subscribe went out when the socket opened, and a
    // lost first answer would otherwise leave them loading forever. A watch
    // taken with no socket is the shell's to carry (`Bridge::connect` asks for
    // it), so nothing is re-asked from this side.
    if (next === 'open') {
      // The gate's marks from before the open notice were dropped at the
      // notice (connectionNotice while the page was not open, stateMoved for
      // the earlier epochs), so an ask reported after the notice keeps its
      // mark through this move.
      this.bounds.rearmLoading();
      // Before the listeners, as the web's `onopen` does: a surface that
      // draws on `open` reads the stamp.
      this.markHeard(Date.now());
    }
    // **Listeners first, then `Showing`.** The page's own re-attach runs on
    // this status and issues its `relist`; the spec's order is re-subscribe,
    // then `Showing`, and the web's `onopen` keeps the same one.
    for (const fn of this.statuses) fn(next);
    if (next === 'open' && this.shown !== null) this.sendShowing(this.shown);
  }

  private refuse(payload: DesktopRefusal): void {
    const refused = subjectFromKey(payload.key);
    const seat = refused === null ? null : seatOfSubject(refused);
    // **A shell-origin refusal names no ask.** The shell's own replacement
    // read can be refused before the page ever minted an ask, and a value
    // that is not a number names none either; only a numeric ask has a mark
    // to drop or a loss to report.
    const ask = typeof payload.ask === 'number' ? payload.ask : null;
    // **The refused ask will get no snapshot**, so its pending mark goes -
    // by the wire ask id the shell echoed, when it named one.
    const lost = (): void => {
      if (ask === null || seat === null) return;
      this.sentAsks.delete(ask);
      this.clearRangeAsk(ask);
      this.reportAskLost(seat, ask, 'subscribe');
    };
    const store = this.stores.byKey(payload.key);
    if (store === undefined) {
      report(`the server refused ${payload.key}, which this client no longer holds`, payload.why);
      lost();
      return;
    }
    // A refusal is an answer: nothing is owed on that subject any more.
    this.bounds.clearKey(payload.key);
    store.refuse(payload.why);
    report(`the subscription to ${payload.key} was refused`, payload.why);
    if (refused === null) return;
    // A refused subject's gap ends with it: the entry would otherwise swallow
    // the next real gap's ask for the connection's life.
    this.streams.end(refused);
    // **The page learns from a frame, not from the store alone.** A seat's
    // readers act on an `error` frame ("a refused subscribe is given to the
    // store it was attributed to"), and a subject store re-reads its refused
    // state on one; without this, a refused board stays on "reading the
    // board..." forever. **The frame names its subject** so a page acts on
    // its OWN refusal and not another subject's.
    this.deliver({
      kind: 'error',
      what: 'subscribe',
      why: payload.why,
      seat,
      subject: refused,
      ...(ask !== null ? { ask } : {}),
    });
    // **The loss is reported after the refusal.** The page's lost handler
    // serves a latched want, and the error frame's own arm is what clears
    // that want for a refused seat; reporting the loss first served the want
    // as a fresh read into the seat the server had just refused.
    lost();
  }

  /**
   * One ask lifecycle event from the shell: record it in the gate by its ask
   * id and forward it to the page's listeners.
   */
  private askEvent(payload: AskPayload, state: 'sent' | 'lost'): void {
    const { seat, ask, kind } = payload;
    if (kind !== 'subscribe' && kind !== 'range') return;
    if (state === 'sent') {
      this.sentAsks.set(ask, { seat, epoch: this.connectionEpoch, kind });
      if (kind === 'subscribe') {
        this.gate.askSent(seat, ask);
      } else {
        this.gate.rangeAskSent(seat, ask);
        this.bindRangeAsk(seat, ask);
      }
      this.emitAsk({ seat, ask, kind, state });
      return;
    }
    this.sentAsks.delete(ask);
    if (kind === 'range') this.clearRangeAsk(ask);
    this.reportAskLost(seat, ask, kind);
  }

  /**
   * Bind the wire ask id the shell reported for a range ask to the in-flight
   * request that made it.
   *
   * The shell mints the id when it writes the frame, in the order it took the
   * asks, so the oldest unbound request for the seat is the one this ask
   * answers.
   */
  private bindRangeAsk(seat: SessionSlot, ask: number): void {
    for (const entry of this.rangeAsks.values()) {
      if (entry.ask !== null || !sameSeat(entry.seat, seat)) continue;
      entry.ask = ask;
      return;
    }
  }

  /** Forget the in-flight range ask whose wire ask id this is. */
  private clearRangeAsk(ask: number): void {
    for (const [key, entry] of [...this.rangeAsks]) {
      if (entry.ask === ask) this.rangeAsks.delete(key);
    }
  }

  /**
   * Clear the in-flight range ask a `seat_frames` answer or a `seat_range`
   * refusal settles.
   *
   * The answer names the ask it answers, so only that range ask is spent; an
   * error that names no ask cannot be matched to one range and spends every
   * range ask on the seat it names (or every range ask, naming no seat).
   */
  private settleRange(message: ServerMessage): void {
    if (message.kind === 'seat_frames') {
      if (typeof message.ask === 'number' && message.ask > 0) this.clearRangeAsk(message.ask);
      return;
    }
    if (message.kind !== 'error' || message.what !== 'seat_range') return;
    if (typeof message.ask === 'number' && message.ask > 0) {
      this.clearRangeAsk(message.ask);
      return;
    }
    const seat = message.seat ?? null;
    for (const [key, entry] of [...this.rangeAsks]) {
      if (seat === null || sameSeat(entry.seat, seat)) this.rangeAsks.delete(key);
    }
  }

  /** Tell the page's ask listeners one event; one throwing must not silence the rest. */
  private emitAsk(event: AskEvent): void {
    for (const fn of this.askListeners) {
      try {
        fn(event);
      } catch (why) {
        report('an ask listener threw', why);
      }
    }
  }

  /**
   * One frame, into the stores and then to every listener - the same order
   * `socket.ts` keeps, so a listener that reads a store sees the frame it is
   * being told about.
   */
  /**
   * The ordering gate, and what it feeds.
   *
   * **The page folds two independent readers off this stream** - the seat
   * store and the chat - so the ordering lives ahead of both: a frame above
   * a hole is held for every reader until its repair lands (`session/stream`),
   * and the desktop gets the same rule the websocket does.
   */
  private readonly gate = new StreamGate({
    ask: (slot, epoch, from, to) => this.seatRange(slot, epoch, from, to),
    emit: (messages) => {
      for (const message of messages) this.deliver(message);
    },
    follows: (slot) => this.stores.get({ session: slot }) !== undefined,
  });

  private heard(message: ServerMessage): void {
    const delivered = this.gate.inbound(message);
    // **The raw answer settles a coalesced range ask before its frames are
    // delivered**: the gate consumes a `seat_frames` answer into the frames
    // it repairs, so the ask it answers is named on this message only.
    this.settleRange(message);
    for (const ordered of delivered) this.deliver(ordered);
  }

  private deliver(message: ServerMessage): void {
    if (
      (message.kind === 'snapshot' || message.kind === 'seat_frames' || message.kind === 'error') &&
      typeof message.ask === 'number'
    ) {
      this.sentAsks.delete(message.ask);
    }
    // Retire the ask this answers before any listener reads the token, so
    // every Chat sees the same ownership answer for the message.
    retireFor(this, message);
    switch (message.kind) {
      case 'greeting': {
        this.heldSettings = settingsFrom(message.settings);
        this.heldSkew = skewOf(message);
        this.heldProtocol = typeof message.version === 'number' ? message.version : null;
        // **The claim is a v40 message, and the greeting decides.** A server
        // below that version answers it as one it does not know, and the
        // refusal is booked on a subscription still waiting for its answer -
        // so the claim is sent from here, never from the open.
        if (this.claimedEnrolment !== null) {
          if (this.heldProtocol !== null && this.heldProtocol >= VAULT_ENROLMENT_CLAIM_PROTOCOL) {
            this.sendClaim(this.claimedEnrolment.enrolment, this.claimedEnrolment.purpose);
          } else {
            report('the server does not speak the vault enrolment claim', this.heldProtocol);
          }
        }
        break;
      }
      case 'settings':
        takeSettings(message.document, this.settingsOwner);
        break;
      case 'snapshot':
        if (message.provenance?.fresh === false) {
          // **A stale answer must not replace the record or disarm the read
          // bound.** The shell stamps `fresh: false` on stale answers from
          // both origins: a shell-initiated read (`replacement`, `catch_up`)
          // whose frames have outrun it, and a page-origin answer the shell
          // judged stale for its folded record. Only its four read-only
          // slices - which no frame carries - are merged into the held
          // snapshot, and only within one occupant (`readOnly`). A store
          // still loading stays loading: a shell-initiated read's fresh answer
          // comes from its own read or the next reply, and a page-origin
          // stale answer's fresh record comes from the seat's own record/read
          // path and next reply; it never seeds an unseeded store.
          this.stores.get(message.subject)?.readOnly?.(message.data);
          break;
        }
        this.bounds.clear(message.subject);
        // **The version lands with the record**, or no patch can ever be
        // placed against it: the shell forwards `snapshot.version` like the
        // socket's own answer carries it.
        this.streams.snapshot(message.subject, message.version, message.data);
        break;
      case 'patch':
        // **The shell forwards this frame and this page had no case for it**,
        // so every patch died on the desktop and the phone while the web
        // applied them (#3102 review). The placing rule is the shared one.
        this.streams.patch(message.subject, message.version, message.data);
        break;
      case 'update': {
        journalUpdate(this, message.update);
        const slot = slotOf(message.update);
        if (slot !== null) this.stores.get({ session: slot })?.push(message.update);
        if (coversHome(message.update)) this.stores.get('home')?.push(message.update);
        break;
      }
      case 'error':
        // A subscribe's refusal arrives as `client://refused`, which is the
        // one that has a store to land in; anything else is reported because
        // no update carries it.
        if (message.what !== 'subscribe')
          report(`the server refused a ${message.what}`, message.why);
        break;
      default:
        break;
    }
    for (const fn of this.listeners) {
      try {
        fn(message);
      } catch (why) {
        report('a message listener threw', why);
      }
    }
  }

  subscribe(what: Subject, options?: { answering?: boolean; review?: boolean; ask?: Ask }): Store {
    if (this.state === 'closed') {
      // Nothing replays a subscribe made after the connection went, so a live
      // store here would promise a snapshot that is never coming.
      return this.stores.refused(what, 'this connection is closed');
    }
    const store = this.stores.open(what);
    this.ask(
      'client_subscribe',
      what,
      options?.answering ?? false,
      options?.review === true,
      options?.ask ?? 'open',
      false,
    );
    // The read this ask owes is bounded from here: nothing else would ask
    // again for a snapshot that simply never came.
    this.bounds.arm(what, this.boundMs);
    return store;
  }

  /**
   * Whether the shell holds a subscription for `what`, as this page knows it.
   *
   * **The page's account of what the shell will carry**, which is the truth it
   * can see: an entry is put up when the shell takes the command and taken
   * down when the page gives it back, when the command never reached the
   * shell, when the connection closes, and when a socket drop ends the seats
   * with it. **An accepted string ask is carried across the shell's own
   * retries**; a seat is carried by the socket that took it, by the shell's
   * offline list for an ask taken while its task was between connections, or
   * by the next `client_connect` for a watch taken with no socket - and a
   * seat the old socket carried is gone with it, the page re-attaches that
   * one. A closed connection holds nothing at all.
   */
  holds(what: Subject): boolean {
    return this.state !== 'closed' && this.held.has(subjectKey(what));
  }

  /**
   * Drop every seat want, keeping the subjects a socket or its retry re-asks.
   *
   * **A socket change ends a seat's subscription**: the shell lets every seat
   * go with the socket that carried it and keeps only its string subjects,
   * and a `client_connect` replaces the task outright. So a drop or a
   * replacement leaves the page's seat wants uncarried: the visit and the
   * connection's open re-ask the seat on screen, and every other seat
   * re-attaches on its next click. A string subject stays held, and the
   * shell's own re-ask is its only ask (#3002).
   */
  private loseSeatWants(): void {
    for (const [key, held] of [...this.held.entries()]) {
      if (held.seat) this.held.delete(key);
    }
  }

  /**
   * One subscribe or relist to the shell, remembered as held until it is not.
   *
   * **The page asks once and the shell carries it.** A watch taken with no
   * socket is the shell's own to ask for when one exists (`Bridge::connect`
   * carries it), so there is no second list of wants here: the shell's held
   * list is the one account, and a re-ask from this side would double what the
   * shell already carries. A command the shell never took is not a
   * subscription: it is dropped from the held list and reported to the page,
   * which is the only way a store waiting on it learns that nothing is coming
   * (#3002).
   */
  private ask(
    command: 'client_subscribe' | 'client_relist',
    what: Subject,
    answering: boolean,
    review: boolean,
    ask: Ask,
    replaces: boolean,
  ): void {
    const key = subjectKey(what);
    this.held.set(key, { seat: seatOfSubject(what) !== null, answering, review });
    // **The ask names the page instance that made it.** The shell spends the
    // readers a replaced page left behind at the next `client_connect`, so
    // every ask carries the id that connect answered with. Until that id
    // lands the ask is held (`beforeDial`), never sent with a placeholder the
    // shell would drop.
    const send = (): void => {
      const instance = this.socket;
      if (instance === null) return;
      // **The ask is on the record before the command crosses** (row
      // aa9ff6bf), so the answer the shell forwards can name why the page
      // asked - including an ask held until the dial answered. A relist
      // replaces the held subscription's read; a subscribe may add one.
      if (replaces) replaceAsk(key, ask);
      else noteAsk(key, ask);
      void invoke(command, { what, answering, review, instance }).catch((why: unknown) => {
        report(
          `a ${command === 'client_subscribe' ? 'subscribe' : 'relist'} could not reach the shell`,
          why,
        );
        this.held.delete(key);
        this.told(what, why);
      });
    };
    if (this.socket === null) {
      this.holdBeforeDial(key, command, what, send);
      return;
    }
    send();
  }

  /**
   * Wait for the dial's id before sending an ask, cancelling one it undoes.
   *
   * **One leaving reader cancels one queued subscribe**, never every ask for
   * the subject: two readers may both have asked before the dial (the
   * counted-subscription pattern a role escalation uses), and the second
   * reader's ask must still cross. The subscribe cancelled is the
   * unsubscribe's own, so the unsubscribe itself never goes; with no queued
   * subscribe to cancel, a leave the shell may still need to hear goes, and
   * a queued relist - which adds no reader - loses its purpose and goes
   * with it. A release takes every queued ask for its subject and still
   * goes itself, because the shell may hold the subject from the page this
   * one replaced. The rest keep the order the page made them in.
   */
  private holdBeforeDial(
    key: string,
    command: 'client_subscribe' | 'client_relist' | 'client_unsubscribe' | 'client_release',
    what: Subject,
    send: () => void,
  ): void {
    if (command === 'client_unsubscribe') {
      const asked = this.beforeDial.findIndex(
        (entry) => entry.key === key && entry.command === 'client_subscribe',
      );
      if (asked !== -1) {
        this.beforeDial.splice(asked, 1);
        // **A queued relist goes with the last departing subscribe.** It
        // adds no reader, and flushing alone would leave the shell a watch
        // with no page-side holder and its record kept for the connection.
        const remaining = this.beforeDial.some(
          (entry) => entry.key === key && entry.command === 'client_subscribe',
        );
        if (!remaining) this.dropQueuedRelists(key);
        return;
      }
      this.dropQueuedRelists(key);
    }
    if (command === 'client_release') {
      for (let at = this.beforeDial.length - 1; at >= 0; at--) {
        if (this.beforeDial[at]?.key === key) this.beforeDial.splice(at, 1);
      }
    }
    this.beforeDial.push({ key, command, what, send });
  }

  /** Drop every queued relist for one subject: it adds no reader. */
  private dropQueuedRelists(key: string): void {
    for (let at = this.beforeDial.length - 1; at >= 0; at--) {
      const entry = this.beforeDial[at];
      if (entry !== undefined && entry.key === key && entry.command === 'client_relist') {
        this.beforeDial.splice(at, 1);
      }
    }
  }

  /** Send the asks held before the dial, in the order they were made. */
  private flushBeforeDial(): void {
    if (this.socket === null) return;
    for (const entry of this.beforeDial.splice(0)) entry.send();
  }

  /**
   * Tell the page the asks waiting for a dial that failed are not coming.
   *
   * Each is the loss a rejected invoke reports (see `ask`): dropped from the
   * holds and told in the error frame its subject's own reader acts on. A
   * leave or a release queued behind them asks for nothing and is dropped
   * with them.
   */
  private failBeforeDial(why: unknown): void {
    for (const entry of this.beforeDial.splice(0)) {
      if (entry.command !== 'client_subscribe' && entry.command !== 'client_relist') continue;
      this.held.delete(entry.key);
      this.told(entry.what, why);
    }
  }

  /**
   * Tell the page a subscribe was never taken, in the frame a refusal rides.
   *
   * **A loss reported only to the log is a blank page nobody can act on.** The
   * frame names its subject so a page acts on its own loss and not another
   * subject's, and `session/live.ts` answers it with a re-ask.
   */
  private told(what: Subject, why: unknown): void {
    this.deliver({
      kind: 'error',
      what: 'subscribe',
      why: why instanceof Error ? why.message : String(why),
      seat: seatOfSubject(what),
      subject: what,
    });
  }

  unsubscribe(what: Subject): void {
    if (this.stores.get(what) === undefined) return;
    const last = this.stores.close(what);
    // **The last page reader is what ends the hold**, as the shell's own count
    // is: a subject two callers watch stays held until both have gone.
    if (last) this.held.delete(subjectKey(what));
    if (last) this.streams.end(what);
    // **The unsubscribe names the page instance too**: a replaced page's
    // in-flight unsubscribe would otherwise decrement a reader the live page
    // holds for the same subject.
    const send = (): void => {
      const instance = this.socket;
      if (instance === null) return;
      void invoke('client_unsubscribe', { what, instance }).catch((why: unknown) => {
        report('an unsubscribe could not reach the shell', why);
      });
    };
    if (this.socket === null)
      this.holdBeforeDial(subjectKey(what), 'client_unsubscribe', what, send);
    else send();
    // The gate stops sequencing a seat the page let go, same as the websocket
    // transport: its news passes through rather than opening a hole over a
    // history nobody is reading.
    const seat = last ? seatOfSubject(what) : null;
    if (seat !== null) {
      this.gate.releaseSeat(seat);
      this.forgetSeatAsks(seat);
    }
  }

  /**
   * Tell the server which seat is on screen.
   *
   * **Remembered and re-sent on every reconnect**: the server's showing is
   * per connection, and a drop ends it. `null` is "nothing of mine is on
   * screen", not "I am not attached".
   */
  showing(seat: SessionSlot | null): void {
    this.shown = seat;
    if (this.state === 'open') this.sendShowing(seat);
  }

  private sendShowing(seat: SessionSlot | null): void {
    void invoke('client_showing', { seat }).catch((why: unknown) => {
      report('a showing could not reach the shell', why);
    });
  }

  /**
   * Claim this connection as one holding an enrolment, so a rotation reaches
   * it and no other. Remembered and re-sent on every reconnect.
   */
  claimVaultEnrolment(enrolment: string, purpose: string): void {
    this.claimedEnrolment = { enrolment, purpose };
    // **A greeting decides, not the open.** The claim is a v40 message; a
    // v39 server answers it as unknown and the refusal lands on a
    // subscription still waiting for its answer. Before a greeting there is
    // nothing to decide, and the greeting sends it.
    if (this.state !== 'open' || this.heldProtocol === null) return;
    if (this.heldProtocol < VAULT_ENROLMENT_CLAIM_PROTOCOL) {
      report('the server does not speak the vault enrolment claim', this.heldProtocol);
      return;
    }
    this.sendClaim(enrolment, purpose);
  }

  private sendClaim(enrolment: string, purpose: string): void {
    void invoke('client_vault_enrolment_claim', { enrolment, purpose }).catch((why: unknown) => {
      report('a vault enrolment claim could not reach the shell', why);
    });
  }

  /**
   * Ask again for a subject whose store this client still holds.
   *
   * **A subscription's two halves die differently.** A socket drop takes the
   * server's half and leaves the store here open; asking again through
   * `subscribe` would count a second reader in the shell, and its count would
   * drift away from the server's. This re-asks with the role the seat already
   * declared.
   */
  relist(what: Subject, options?: { answering?: boolean; review?: boolean }): void {
    // **The shell's held declaration carries the role and the scope**, so a
    // relist adds no reader and only raises what it is given: the entry this
    // side keeps is the last ask's, which is what an open later re-asks.
    const held = this.held.get(subjectKey(what));
    this.ask(
      'client_relist',
      what,
      (held?.answering ?? false) || options?.answering === true,
      options?.review === true,
      'resubscribe',
      true,
    );
    // **A relist owes its answer a deadline like a subscribe does.** The
    // snapshot can be lost the same way, and the page's lost-ask retry
    // reaches an ask through this door too (#3002).
    this.bounds.arm(what, this.boundMs);
  }

  /** The held declaration only: nothing on the wire, no store, no reader. */
  declare(what: Subject, options: { review: boolean }): void {
    // **A closed connection declares nothing.** `end` nulls the socket, so a
    // destroyed page's late clear would otherwise cross as the no-instance
    // ask and land on whatever connection is live.
    if (this.state === 'closed') return;
    // **The declaration names the page instance too.** It flips the shell's
    // held scope, which a reconnect reads back, so a replaced page's late
    // clear must not downgrade the live page's review read into an ordinary
    // one. No id yet is the ask a page makes before its dial answers, which
    // the shell takes as stated.
    void invoke('client_declare', { what, review: options.review, instance: this.socket }).catch(
      (why: unknown) => {
        report('a declaration could not reach the shell', why);
      },
    );
  }

  /**
   * Give a subject back entirely: every store reader this page holds for it,
   * and every subscription the shell holds for it.
   *
   * **The shell owns the count**: the page may hold two readers where the
   * wire holds one, so the unsubscribe frames are the bridge's to send.
   */
  release(what: Subject): void {
    while (this.stores.get(what) !== undefined) this.stores.close(what);
    this.streams.end(what);
    this.held.delete(subjectKey(what));
    // **A release names the page instance as the other asks do**: it removes
    // the shell's watch and record outright, so a replaced page's in-flight
    // release must not take the live page's subscription with it.
    const send = (): void => {
      const instance = this.socket;
      if (instance === null) return;
      void invoke('client_release', { what, instance }).catch((why: unknown) => {
        report('a release could not reach the shell', why);
      });
    };
    if (this.socket === null) this.holdBeforeDial(subjectKey(what), 'client_release', what, send);
    else send();
    // The gate stops sequencing it: a released seat's news passes through
    // rather than opening a hole over a history nobody is reading.
    const seat = seatOfSubject(what);
    if (seat !== null) {
      this.gate.releaseSeat(seat);
      this.forgetSeatAsks(seat);
    }
  }

  /**
   * Probe the link now: a page returning from the background asks, because
   * its own timers slept through the spell the shell's socket lived in.
   *
   * The shell owns the deadline; this only asks it to send the probe.
   */
  probe(): void {
    if (this.state !== 'open') return;
    void invoke('client_probe').catch((why: unknown) => {
      report('a probe could not reach the shell', why);
    });
  }

  /** `true` when the ask went, which is what a bound re-arms on. */
  refresh(what: Subject, options?: { review?: boolean; ask?: Ask }): boolean {
    // Nothing to ask when the socket is down: the reconnect re-subscribes
    // everything held, and that answer is fresher than this ask would be.
    if (this.state !== 'open') return false;
    // **A refresh unsubscribes and re-subscribes**, so it replaces the
    // outstanding read rather than queueing behind it; its ask events report
    // the new ask and the released one by their wire ask ids.
    replaceAsk(subjectKey(what), options?.ask ?? 'refresh');
    // **A re-ask that states no scope keeps the shell's held one.** The
    // bound arms either way: a sessionless review read's wait is bounded
    // server-side, and the bound's slow-retry trade covers a check that
    // lands inside it.
    const stated = options?.review;
    this.bounds.arm(what, this.boundMs);
    // **The refresh names the page instance too.** It is not only a whole
    // read: the shell unsubscribes and re-subscribes on the live socket and
    // keeps a held entry for it, so a replaced page's late refresh would
    // put an extra read - and a string entry the socket re-asks on every
    // retry - on the connection the new page owns. No id yet is the ask a
    // page makes before its dial answers, which the shell takes.
    const payload =
      stated === undefined
        ? { what, instance: this.socket }
        : { what, review: stated, instance: this.socket };
    const key = subjectKey(what);
    void invoke('client_refresh', payload).then(
      (issued: unknown) => {
        if (issued === false) {
          // **A refresh the shell declines leaves no answer owed** - a stale
          // instance, an unkeyable subject or no socket - so stop the bound
          // from re-arming for it. An older shell answers no boolean, which
          // keeps today's behaviour.
          this.bounds.clearKey(key);
          report(
            'the shell declined the refresh (stale instance, unkeyable subject, or no socket)',
            what,
          );
        }
      },
      (why: unknown) => {
        report('a refresh could not reach the shell', why);
      },
    );
    return true;
  }

  dispatch(command: Command, at?: SessionSlot): Promise<unknown> {
    // **A prompt's refusal is its own row's.** The item carries the reason and
    // the retry, so a notice line beside it would tell the same loss twice;
    // every other command has no item, and the line is where its loss draws.
    const item = variantOf(command) === 'prompt_under';
    // Before anything is registered, so a command that never went leaves no
    // promise behind for a later failure to reject.
    if (this.state !== 'open') {
      if (at !== undefined && !item) {
        refused(at);
        journalRefusal(this, subjectKey({ session: at }), NOT_SENT);
      }
      throw new Error('the socket is not open');
    }
    const reply = ANSWERS_THROUGH_A_REPLY.has(variantOf(command));
    const answer = invoke<unknown>('client_dispatch', { command, reply });
    if (reply) return answer;
    // **The shell answers once its writer has put the frame on the socket**,
    // so this resolution is the crossing rather than the hand-off, and its
    // rejection is the socket having gone between this page's status and the
    // write.
    //
    // **A status that leaves `open` settles it too.** The invoke has no
    // timeout of its own, and a half-dead link never answers one: without the
    // status arm the promise waits for as long as the page is up, and the
    // message behind it says `sending` for minutes (measured 2026-11-27:
    // 15:25-15:46, no frames, no close). The rejection is the same loss the
    // writer's failure reports, so one path draws it.
    const crossed = new Promise<null>((resolve, reject) => {
      let settled = false;
      const refuse = (why: string): void => {
        if (settled) return;
        settled = true;
        this.crossing.delete(refuse);
        reject(new Error(why));
      };
      this.crossing.add(refuse);
      answer.then(
        () => {
          if (settled) return;
          settled = true;
          this.crossing.delete(refuse);
          resolve(null);
        },
        (why: unknown) => refuse(why instanceof Error ? why.message : String(why)),
      );
    });
    void crossed.catch((why: unknown) => {
      report('a command could not cross to the shell', why);
      // The same reader-facing line the synchronous refusal draws (#1638):
      // a command that did not leave is the loss the person pressed into,
      // whichever half of the connection found out. A prompt's own row is
      // that line, so it is not drawn twice.
      if (at !== undefined && !item) {
        refused(at);
        journalRefusal(this, subjectKey({ session: at }), NOT_SENT);
      }
    });
    return crossed;
  }

  more(
    conversation: SessionSlot,
    before: string | null = null,
    turns: number = MORE_TURNS,
  ): boolean {
    if (this.state !== 'open') return false;
    void invoke('client_more', { conversation, before, turns }).catch((why: unknown) => {
      report('an ask for older turns could not reach the shell', why);
    });
    return true;
  }

  /**
   * Ask a seat for the frames its stream emitted between two numbers.
   *
   * A request for the identical range while one is still unanswered reports
   * true without invoking the shell again or reporting an ask of its own:
   * the answer already on its way serves both askers.
   */
  seatRange(slot: SessionSlot, epoch: string | null, from: number, to: number): boolean {
    if (this.state !== 'open') return false;
    const key = rangeKey(slot, epoch, from, to);
    if (this.rangeAsks.has(key)) return true;
    const entry: { seat: SessionSlot; ask: number | null } = { seat: slot, ask: null };
    this.rangeAsks.set(key, entry);
    // The ask id arrives through `client://ask` once the shell has written
    // the frame; the gate and the page's listeners learn of it there.
    void invoke('client_seat_range', { slot, epoch, from, to }).then(
      (issued: unknown) => {
        // A shell that answered false took no socket, so no ask event or
        // answer is coming for the entry.
        if (issued === false && this.rangeAsks.get(key) === entry) this.rangeAsks.delete(key);
      },
      (why: unknown) => {
        if (this.rangeAsks.get(key) === entry) this.rangeAsks.delete(key);
        report('a repair ask could not reach the shell', why);
      },
    );
    return true;
  }

  commitDiff(session: SessionSlot, sha: string): boolean {
    if (this.state !== 'open') return false;
    void invoke('client_commit_diff', { session, sha }).catch((why: unknown) => {
      report("an ask for a commit's diff could not reach the shell", why);
    });
    return true;
  }

  fileContent(session: SessionSlot, path: string, sha: string | null): boolean {
    if (this.state !== 'open') return false;
    void invoke('client_file_content', { session, path, sha }).catch((why: unknown) => {
      report("an ask for a file's content could not reach the shell", why);
    });
    return true;
  }

  readDocument(session: SessionSlot, path: string, reviewable: boolean): boolean {
    if (this.state !== 'open') return false;
    void invoke('client_read_document', { session, path, reviewable }).catch((why: unknown) => {
      report('a document read could not reach the shell', why);
    });
    return true;
  }

  frame(bytes: Uint8Array): boolean {
    if (this.state !== 'open') return false;
    // A take's frames cross as a plain number array: the invoke payload is
    // JSON, so a typed array would arrive as an object and not as bytes.
    void invoke('client_frame', { bytes: Array.from(bytes) }).catch((why: unknown) => {
      report('a dictation frame could not reach the shell', why);
    });
    return true;
  }

  browserInput(event: BrowserInputEvent): boolean {
    if (this.state !== 'open') return false;
    void invoke('client_browser_input', { event }).catch((why: unknown) => {
      report('a browser gesture could not reach the shell', why);
    });
    return true;
  }

  onBrowserFrame(fn: (frame: BrowserFrame) => void): () => void {
    this.frames.add(fn);
    return () => {
      this.frames.delete(fn);
    };
  }

  onMessage(fn: (message: ServerMessage) => void): () => void {
    this.listeners.add(fn);
    return () => {
      this.listeners.delete(fn);
    };
  }

  onAsk(fn: (event: AskEvent) => void): () => void {
    this.askListeners.add(fn);
    return () => {
      this.askListeners.delete(fn);
    };
  }

  onStatus(fn: (status: ConnectionStatus) => void): () => void {
    this.statuses.add(fn);
    return () => {
      this.statuses.delete(fn);
    };
  }

  store(what: Subject): Store | undefined {
    return this.stores.get(what);
  }

  settings(): ClientSettings | null {
    return this.heldSettings;
  }

  skew(): Skew | null {
    return this.heldSkew;
  }

  serverProtocol(): number | null {
    return this.heldProtocol;
  }

  status(): ConnectionStatus {
    return this.state;
  }

  lastHeard(): number | null {
    return this.heardAt;
  }

  onHeard(fn: (at: number) => void): () => void {
    this.heardListeners.add(fn);
    return () => this.heardListeners.delete(fn);
  }

  close(): void {
    this.closing = true;
    this.move('closed');
    // **A closed connection holds nothing**: nothing replays a subscribe made
    // after it went, and no open is coming to carry a held want. A queued
    // ask is the same nothing: its dial never answered, or the connection is
    // gone before the flush.
    this.held.clear();
    this.beforeDial.length = 0;
    // A closed connection has nothing to ask on.
    this.bounds.stop();
    if (this.beat !== null) clearInterval(this.beat);
    this.beat = null;
    for (const stop of this.stops) stop();
    this.stops = [];
    this.end();
  }

  /**
   * Shut the shell's socket this page opened, and only that one.
   *
   * **Nothing before the dial answers**: the id does not exist yet, and the
   * dial's own continuation closes the socket the moment it arrives.
   */
  private end(): void {
    const opened = this.socket;
    this.socket = null;
    this.askListeners.clear();
    if (opened === null) return;
    void invoke('client_close', { id: opened }).catch(() => {
      // The shell is gone; the connection is closed here either way.
    });
  }
}

/** The desktop's connection to `url`. */
export function connectRust(url: string, boundMs: number = READ_BOUND_MS): Connection {
  return new RustConnection(url, boundMs);
}
