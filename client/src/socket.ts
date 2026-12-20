/**
 * The connection to a running forge: one socket, the stores it answers into,
 * and the reconnect that puts it back.
 *
 * **The socket carries no history.** A reconnect is a new connection - the
 * server's registry of who is watching what lived on the old one - so
 * everything held here is asked for again, the same number of times it was
 * asked for before, and the stores keep what they had until the fresh answer
 * arrives. Blanking them first would show the reader a page emptying and
 * refilling on every blip.
 */

import { dropAsks, retireFor } from './ask-ledger';
import { journalRefusal, journalUpdate } from './eviction-journal';
import { report } from './report';
import { refused, NOT_SENT } from './refusals';
import { StreamGate } from './session/stream';
import {
  MORE_TURNS,
  RELEASED_BEFORE_ANSWER,
  VAULT_ENROLMENT_CLAIM_PROTOCOL,
  isSnapshotPush,
  seatOfSubject,
  skewOf,
  slotOf,
  subjectKey,
  type AskEvent,
  type BrowserFileWire,
  type BrowserInputEvent,
  type ClientMessage,
  type Command,
  type ServerMessage,
  type SessionUpdate,
  type Skew,
  type Subject,
} from './protocol';
import {
  noteAsk,
  noteSnapshot,
  noteSubscribe,
  replaceAsk,
  type Ask,
  type PerfRecord,
} from './perf';
import { Stores, type Store } from './stores';
import { coversHome } from './wire/fleet';
import { SubjectStreams } from './wire/apply';
import { terminalInputFrame, terminalOutputFrame, type TerminalOutputFrame } from './wire/terminal';
import { settingsFrom } from './wire/types';
import { takeSettings } from './shell/settings-frame';
import type { ClientSettings, SessionSlot } from './wire/types';
import { playSamples } from './browser/audio';

/** Where a connection is in its life. */
export type ConnectionStatus = 'connecting' | 'open' | 'closed';

/**
 * A chunk send waited out its drain deadline without the write buffer
 * falling below the mark. Distinct from a closed socket: the link is still
 * open, it just did not drain in time.
 */
export class ChunkDrainTimeout extends Error {
  constructor() {
    super('the link did not drain a chunk in time');
    this.name = 'ChunkDrainTimeout';
  }
}

export interface Connection {
  /**
   * Watch a subject, and get the store it is answered into.
   *
   * `answering` says whether this client has the surface to answer prompts,
   * and it is off unless said otherwise. Every prompt reaches every
   * subscriber, and a permission, question or tool ask parks for the person
   * whoever is attached - a client that attaches later reads it from the
   * seat's `pending_asks`. The role decides only the browser and terminal
   * hand-offs, which raise only where a view can draw them. **The role
   * belongs to the CONNECTION, not to the subject**, and a client that can
   * answer states it once, usually on the first subscribe it makes.
   *
   * A page that cannot prompt - a probe, a headless observer - must not
   * declare the role: it would be handed a browser or terminal hand-off
   * nothing on that page can draw.
   *
   * Counted rather than idempotent, because the server counts it too: two
   * subscribes to one subject are two subscriptions, and one unsubscribe must
   * not take the seat out of the set the other is still watching.
   */
  subscribe(what: Subject, options?: { answering?: boolean; review?: boolean; ask?: Ask }): Store;
  unsubscribe(what: Subject): void;
  /**
   * Whether this connection holds a subscription for `what`.
   *
   * **A held want is one the connection keeps asking for**: on the wire it is
   * the server's subscription, and while a socket is down it is an ask a half
   * of the connection will re-send when one opens. What it is not is a store -
   * a subscribe answers a store on a closed connection and while connecting
   * alike - so a page that counted a store as a subscription would leave a
   * seat nothing ever asks again (#3002).
   *
   * **Where a transport keeps no seat wants itself, the page's shown seat is
   * the one it re-attaches**, and a drop there ends the claim with the
   * server's. Which half carries it is the transport's business; this answers
   * whether the want is carried at all.
   */
  holds(what: Subject): boolean;
  /**
   * Ask again for a subject this connection already holds.
   *
   * A pair rather than a bare `subscribe`: the server counts a subscription
   * per subscribe and removes one per unsubscribe, and that count is what it
   * filters every update against, so a second subscribe with nothing given
   * back would grow the list for the life of the connection.
   *
   * **Answers whether the ask really went**, which a caller racing a drop
   * needs: a connection that is down or closed has nothing to ask on.
   */
  /**
   * Ask for a subject again. `review` is the review page's own read: the
   * server refreshes the branch diff's base before it encodes the record,
   * which every other read does not wait on.
   */
  refresh(what: Subject, options?: { review?: boolean; ask?: Ask }): boolean;
  /**
   * Tell the server which seat is on screen.
   *
   * **Remembered and re-sent on every reconnect**: the server's showing is
   * per connection, and a drop ends it. `null` is "nothing of mine is on
   * screen", not "I am not attached".
   */
  showing(seat: SessionSlot | null): void;
  /**
   * Claim this connection as the one holding an enrolment's sealed blob.
   *
   * **The claim is per connection and re-sent on every reconnect**: the
   * core's registry of claims lives on the connection, so a device that holds
   * an enrolment states it once and this transport re-states it whenever the
   * socket opens. A refused claim is silence; the next start falls back to
   * the password.
   */
  claimVaultEnrolment(enrolment: string, purpose: string): void;
  /**
   * Ask again for a subject whose store this client still holds.
   *
   * **A subscription's two halves die differently.** A socket drop takes the
   * server's half and leaves the store here open; asking again through
   * `subscribe` would open a second store, and its count would drift away
   * from the server's. This re-asks with the role the subject already
   * declared, and puts it back in the list a reconnect re-asks.
   */
  relist(what: Subject, options?: { answering?: boolean; review?: boolean }): void;
  /**
   * Change a subject's held declaration **without asking the server for
   * anything at all**.
   *
   * The scope belongs to the page holding the seat, and a page that lets its
   * review read go has to say so: a plain re-ask would put a declaration on
   * the wire, and left unsaid the transport would keep re-asking as the
   * review read long after the page went - one base fetch and pinned scan per
   * reviewed seat, on every reconnect nobody asked for.
   */
  declare(what: Subject, options: { review: boolean }): void;
  /**
   * Give a subject back entirely: every store reader this side holds for it,
   * and every subscription the server holds for it.
   *
   * **The count is the SERVER's, not the page's.** A resume asks once for
   * the seat it re-attaches, so this side may hold two readers where the
   * wire holds one; walking the readers would send an unsubscribe the server
   * does not hold and leave one it does.
   */
  release(what: Subject): void;
  /**
   * Send a core command, answering whether it crossed.
   *
   * The commands in `ANSWERS_THROUGH_A_REPLY` whose outcome rides a reply
   * promise that reply's body.
   * Every other command promises `null` once the transport has taken it -
   * the frame handed to the socket - so a caller that clears state on send
   * clears only what actually left. A rejection on that path is a command
   * that did NOT cross: the socket went between the open check and the write.
   *
   * **A fire-and-forget caller may ignore the promise**, and the transport
   * still reports a loss; one that needs certainty awaits it.
   *
   * **The choice of reply is not the caller's.** The server refuses a
   * `reply_to` on a command that does not answer through one, and refuses
   * its absence on a command that does, dispatching in neither case - so
   * which of the two this is gets decided here, from the variant's name,
   * rather than left for every page to remember.
   *
   * **A call while the socket is closed THROWS**, synchronously, before
   * anything is registered. The command is dropped, no answer is coming to
   * carry that news, and the throw is the only channel left. It throws
   * rather than rejecting because a promise is then never created for a
   * command that did not go, and a rejection nobody awaits is an error
   * nobody sees.
   *
   * **A reply command's rejection is ambiguous on purpose**: the command may
   * never have crossed (the socket write failed) or it may have crossed
   * with no usable answer (its connection closed, or the reply never came -
   * an older server answers a command it does not know with an `error`
   * frame naming no reply). A caller that dispatches one of those commands owes
   * the returned promise an answer: nothing else carries the outcome.
   */
  dispatch(command: Command, at?: SessionSlot): Promise<unknown>;
  /**
   * Ask for older turns of one conversation, answering whether the ask went.
   *
   * `false` means the socket was not open and no page is coming. A page that
   * set a loading flag on the strength of this call would otherwise clear it
   * on a reply that never arrives.
   *
   * A page reaches `onMessage` rather than a promise: `Page` carries no id to
   * pair it with its ask, so two asks for one conversation could not be told
   * apart, and asking twice at once is ordinary rather than a mistake.
   */
  more(conversation: SessionSlot, before?: string | null, turns?: number): boolean;
  /**
   * Ask for one commit's own diff, for a review page's commit scopes.
   *
   * Answered by a `commit_diff` message on `onMessage` or an `error` naming
   * it; `false` means the socket was not open and no answer is coming.
   */
  commitDiff(session: SessionSlot, sha: string): boolean;
  /**
   * Ask for one file's whole content at a revision, for the review page's
   * between-hunk expansion.
   *
   * `sha` is the scope's own revision and `null` the seat's branch tip. The
   * answer is a `file_content` message, read off `onMessage`; `false` means
   * the socket was not open and no answer is coming.
   */
  fileContent(session: SessionSlot, path: string, sha: string | null): boolean;
  /**
   * Ask for one document, by the seat whose tree its path resolves against.
   *
   * One ask for one read, answered by a `document_read` message carrying
   * the seat back - so a page holding two seats routes each answer to its
   * own viewer - or an `error` naming it. `false` means the socket was not
   * open and no answer is coming.
   */
  readDocument(session: SessionSlot, path: string, reviewable: boolean): boolean;
  /**
   * Ask a seat for the frames its stream emitted between two numbers.
   *
   * The repair a client runs on a gap it read in the sequence, and silent in
   * both directions: nothing on a page announces it, and the answer's frames
   * fold through the same path a live frame does. `false` means the socket was
   * not open and no answer is coming - which costs nothing, because the frames
   * a reconnect's snapshot carries are the whole record and say where the
   * stream stands.
   *
   * **An identical ask already in flight is not sent twice.** The ordering
   * gate and the seat store can both ask for the same stretch on one answer;
   * while a `seat_range` frame naming that seat, epoch and range is
   * unanswered, a second request for it rides the first frame's answer and
   * puts nothing on the wire, reporting no ask of its own.
   */
  seatRange(slot: SessionSlot, epoch: string | null, from: number, to: number): boolean;
  /**
   * Send one binary frame: dictation audio, and nothing else the socket
   * carries.
   *
   * Answers whether it went. `false` means the socket is not open, and the
   * take holding that frame keeps it rather than losing it - which is what
   * the ring is for.
   */
  frame(bytes: Uint8Array): boolean;
  /**
   * Send one binary chunk, paced on the socket's write buffer.
   *
   * The bytes are handed to the socket at once. Resolves `true` when the
   * socket is open and its write buffer is at or below 256 KiB, or once a
   * shared 8 ms drain check sees it there; resolves `false` when the socket
   * is not open, the write threw, or the socket closed before it drained;
   * rejects with a [`ChunkDrainTimeout`] when 30 s passed without draining.
   */
  sendChunk(bytes: Uint8Array): Promise<boolean>;
  /**
   * Start or stop tailing one call's output on this connection.
   *
   * A state assertion, not a request: set semantics per connection, session
   * and call id. Nothing answers it; a closed socket does nothing, and the
   * caller re-arms watches when the connection opens again.
   */
  watchCallOutput(session: SessionSlot, callId: string, watch: boolean): void;
  /**
   * One input event from the controlling viewer.
   *
   * **The wire carries the gesture, not CDP**: a press, a wheel, a key or
   * inserted text, with the modifier keys held. The server turns it into the
   * engine's own input.
   */
  browserInput(event: BrowserInputEvent): boolean;
  /**
   * Answer one `browser_file_dialog` with the files the person chose, or none
   * for a cancel or an empty pick.
   *
   * Answers `false` when the socket is not open; no answer crosses.
   */
  browserFileAnswer(id: number, files: BrowserFileWire[]): boolean;
  /**
   * The page's own perf records, carried over the socket. Every connection
   * `connect()` returns carries it: the web platform sends its records here
   * to reach the server's `forge-perf-web.log`, while the shell platform
   * writes the same records through its `client_perf` command.
   *
   * Answers whether the batch went: `false` means the socket is down, and the
   * caller drops it rather than queueing an unbounded backlog. Optional only
   * for a connection double that omits it.
   */
  clientPerf?(records: PerfRecord[]): boolean;
  /**
   * Hear each browser frame the server relays, as its host's own wire: the
   * profile id, the sequence, the view size, the key flag and the encoded
   * pixels. The page draws them on its canvas on every client.
   */
  onBrowserFrame(fn: (frame: BrowserFrame) => void): () => void;
  /** Every message the server sent, unparsed by anything here. Answers a function that stops listening. */
  onMessage(fn: (message: ServerMessage) => void): () => void;
  /**
   * Watch each subscribe and `seat_range` ask's lifecycle: `sent` when its
   * wire frame is written, `lost` when the ask is cancelled, refused or
   * dropped before it is answered.
   *
   * The ordering layers (`session/stream` and `session/live`) key their
   * per-ask marks and range-ask entries by the wire ask id this reports.
   * Answers a function that stops listening.
   */
  onAsk(fn: (event: AskEvent) => void): () => void;
  /**
   * Watch where the connection is in its life, which a page draws from: a
   * page that keeps its contents across a drop still has to say it is
   * reconnecting, or it draws pre-drop data as though it were live.
   */
  onStatus(fn: (status: ConnectionStatus) => void): () => void;
  store(what: Subject): Store | undefined;
  /**
   * The axes the greeting carried, before a settings frame lands. Mark,
   * theme and font are the frame's to apply; this carries the dictate axes
   * and the pre-attach copy.
   */
  settings(): ClientSettings | null;
  /**
   * This connection's identity for the settings frame. The shell takes it
   * when it takes the connection, so a launch a submit replaced cannot
   * re-theme the page with its own document. Absent on a double that never
   * receives one; the shell falls back to the connection object.
   */
  readonly settingsOwner?: object;
  /**
   * What the last greeting said that this client's own protocol does not
   * agree with, or `null` when they agree.
   *
   * Set for any server whose protocol differs from this client's own: the
   * surfaces draw the notice and name the two builds from here rather than
   * from a number they have no build for.
   */
  skew(): Skew | null;
  /**
   * The protocol the last greeting carried, or `null` before one lands.
   *
   * The number behind `skew()`, kept whether or not there is a skew: the
   * footer draws both sides of the pair, so a match is a fact to show and
   * not the absence of a notice.
   */
  serverProtocol(): number | null;
  status(): ConnectionStatus;
  /**
   * When the link last delivered, stamped at each open and on every inbound
   * frame, or `null` before the connection has ever opened.
   *
   * **The page's own silence clock.** `silence.ts`'s line reads it against
   * `status()`, the transport's account of the link; `Shell.svelte` seeds
   * that line from here at boot. A transport whose own loop has stopped
   * reporting leaves the page only this; the measured case is the 8 November
   * server wedge, where the process stayed up and the page heard nothing.
   */
  lastHeard(): number | null;
  /**
   * Watch the link's inbound clock as it moves, and answer a function that
   * stops watching.
   *
   * **A frame can arrive without any state the page tracks changing** - a
   * pong carries nothing, and the browser's and terminal's binary frames
   * arrive on events of their own - so a surface that read
   * `lastHeard()` on a timer would lag a frame by up to a tick, and in a
   * throttled background tab by much more. This is the edge that moves: one
   * call per frame, with the stamp the connection recorded.
   */
  onHeard(fn: (at: number) => void): () => void;
  /**
   * Probe the link now rather than waiting out its quiet.
   *
   * A page returning from the background sends this first: the socket may
   * have died while the page slept, and the deadline is what turns that into
   * the reconnect the page needs.
   *
   * **Only a server that has greeted THIS connection and speaks the probe is
   * asked**, and a probe already out is left standing rather than re-armed -
   * a person returning every few seconds must not keep a dead link open.
   */
  probe(): void;
  close(): void;
}

/**
 * The commands a PAGE dispatches that answer through a reply.
 *
 * The server's own set is `answers_through_a_reply`, which also carries
 * commands the server dispatches itself, like a hand-off's answer. These are
 * the page commands with nothing behind them on the wire: a client that omits
 * `reply_to` for one of them has no second way to learn what happened.
 *
 * **One list for every client.** Every client dispatches through this set
 * rather than keeping a copy: a second copy once drifted and left the vault's
 * three commands reply-less on every native client.
 */
export const ANSWERS_THROUGH_A_REPLY: ReadonlySet<string> = new Set([
  'spawn_thread',
  'despawn_thread',
  'upsert_review_thread',
  'delete_review_thread',
  'submit_review',
  // A biometric release's blob rides the reply, which the web gate fetches
  // before it unwraps. The rotation's update-only rewrite answers
  // `true`/`false`, which decides whether the vault locks.
  'biometric_release',
  'biometric_rewrite',
  // The three share-upload commands: the transport answers them from its
  // own inbox registry, and the reply carries the upload id, the offsets or
  // the written paths.
  'file_upload_begin',
  'file_upload_resume',
  'file_upload_end',
]);

/**
 * The bound one reply-carrying dispatch is given. The server answers in
 * milliseconds; a reply that outlives this is the version-skew case an
 * `error` frame answers without a reply id, or a wedge - and a caller parked
 * on it would never return. **A despawn is exempt**: its server path removes a
 * worktree and reaps a branch first, which can run for minutes (#1922, #1113),
 * so no finite bound is honest.
 */
export const REPLY_BOUND_MS = 10_000;

/**
 * The bound on a browser attach, which is longer than a command's.
 *
 * **A cold profile starts a host and a driver before it can answer**, and a
 * measured cold start is about 14 s - so the command bound would report every
 * first attach as failed and then log the answer nobody waited for.
 */
const ATTACH_BOUND_MS = 30_000;

/** The bound this command gets, or `null` for a despawn. */
export function replyBoundFor(variant: string, bound: number): number | null {
  if (variant === 'despawn_thread') return null;
  return bound;
}

/** One command's caller, waiting for the reply that answers it. */
type PendingReply = {
  resolve: (body: unknown) => void;
  reject: (why: Error) => void;
  /** Absent for a command with no bound (a despawn). */
  timer?: ReturnType<typeof setTimeout>;
};

/**
 * How long to wait before the first re-ask, and the ceiling it doubles up to.
 *
 * Exported because `socket.test.ts` derives its absence windows from it: a
 * re-ask after a drop arrives on this beat, so raising the beat must widen
 * those windows rather than silently outrun them.
 */
export const RETRY_MS = 50;
/**
 * Exported because `session/live.test.ts` derives its wait deadline from it:
 * raising the ceiling must not silently shorten every wait in that file.
 */
export const MAX_RETRY_MS = 2000;

/**
 * How long the link may be quiet before this side asks it a question.
 *
 * **A browser page cannot send a WebSocket Ping**, so liveness is an
 * application frame the server answers. Any inbound frame answers it; this
 * only goes out after a spell with nothing at all.
 */
export const LIVENESS_EVERY_MS = 15_000;

/**
 * How long a probe may go unanswered before the socket is called dead.
 *
 * **A page sees whole messages only, so this must tolerate the server's own
 * single-write bound.** The server ends a connection whose write takes longer
 * than 60 s (`crates/forge-server/src/transport.rs`), and while it writes a
 * frame - a 3.5 MB seat, measured at 31.6 s to a slow client - its pong
 * queues behind that frame, however early the probe is read. A 10 s deadline
 * here would close a live socket mid-frame, redial, and re-ask the same
 * record for ever. A page has no byte-level event to count, so it waits out
 * a whole frame instead of probing mid-write.
 *
 * The expiry closes the socket, which is the existing drop path: the status
 * moves to `connecting` and the retry is scheduled. Worst-case detection is
 * the two added together.
 */
export const LIVENESS_DEAD_MS = 65_000;

/**
 * The protocol that added `ping` and `pong`.
 *
 * **An older server answers a probe with `client_message`**, and that error is
 * the one the refusal arm books on the oldest waiting subscribe - so a probe
 * sent to a skewed server would mark a healthy subject refused. The client
 * knows the server's number from the greeting, so it asks nothing of one that
 * cannot answer.
 */
export const LIVENESS_PROTOCOL = 20;

/**
 * How long a dial may hang before it is abandoned and retried.
 *
 * **The greeting bound is not this one**: `attempt.ts`'s `HANDSHAKE_MS` runs on
 * the connect screen only, and a reconnect's `new WebSocket` had no timer at
 * all - a peer that accepted TCP and stalled the handshake waited on the
 * browser's own timeout.
 */
export const DIAL_BOUND_MS = 10_000;

/**
 * A command's variant name.
 *
 * Externally tagged commands have exactly one key, so anything else is a
 * caller that spread two of them together - and the server would refuse the
 * result as a message it does not know, which reads at the far end as a
 * command that silently never ran. Thrown here, where the caller can see it.
 *
 * A unit variant IS its name, and it has no keys to count.
 */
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

/** The kind tag a browser frame carries, which is the wire's own. */
const BROWSER_FRAME_TAG = 1;

/** The kind tag a browser's audio packet carries. */
const BROWSER_AUDIO_TAG = 2;

/** One browser audio frame's header, the tag included. */
const BROWSER_AUDIO_HEADER_BYTES = 14;

/**
 * The binary kind a compressed JSON frame crosses as.
 *
 * Kind 1 is a relayed browser frame and kind 2 its audio; this one is a whole
 * `ServerMessage` body, gzipped, for a client that declared it can inflate
 * one. The server sends it only to a connection that asked (see
 * [`declaringCompression`]), so a server that predates it never sends one.
 * `forge_primitives::wire::COMPRESSED_JSON_TAG` is the Rust half's copy, and
 * a test there pins the two together.
 */
const COMPRESSED_JSON_TAG = 3;

/**
 * The bound on what a compressed frame may inflate to, in bytes.
 *
 * **Compressed bytes do not bound the inflated size**: a gzip body can
 * inflate far past what crossed the socket, so the page stops one byte past
 * this limit rather than grow without bound.
 */
export const MAX_INFLATED_BYTES = 256 << 20;

/**
 * The address this page dials, with the compression capability declared.
 *
 * **A query on the socket URL is the declaration.** A server that predates
 * the compressed frame kind ignores a parameter it does not read and keeps
 * sending text, which this page parses as it always did; a server that reads
 * it sends frames over its threshold compressed.
 */
function declaringCompression(url: string): string {
  // **A browser without the API must not declare the capability** (#2560):
  // the server would compress for it, every large frame would fail to
  // inflate, and the seat would load forever with only a console report.
  if (typeof DecompressionStream === 'undefined') return url;
  const parsed = new URL(url);
  parsed.searchParams.set('deflate', '1');
  return parsed.toString();
}

/**
 * One compressed frame's JSON body, inflated in the inbound queue.
 *
 * **`DecompressionStream` is the platform's own**, so it works on the web,
 * in the desktop webview and in Android's, with no dependency to carry. The
 * caller awaits it inside the one ordered queue, so the frames behind it are
 * delivered after it.
 */
export async function inflate(bytes: Uint8Array, limit: number): Promise<string> {
  const body = new Blob([bytes as BlobPart]).stream().pipeThrough(new DecompressionStream('gzip'));
  const reader = body.getReader();
  const decoder = new TextDecoder();
  let text = '';
  let read = 0;
  for (;;) {
    const { done, value } = await reader.read();
    if (done) break;
    read += value.byteLength;
    if (read > limit) {
      await reader.cancel();
      throw new Error(
        `a compressed frame inflated past the ${limit} byte bound this socket documents`,
      );
    }
    text += decoder.decode(value, { stream: true });
  }
  return text + decoder.decode();
}

/**
 * One relayed browser frame, as the host encoded it.
 *
 * The server re-encodes nothing: the payload is the host's own WebP and the
 * header states the size it was painted at, so a viewer decodes rather than
 * stretches.
 */
export interface BrowserFrame {
  /** The profile's wire id, from the `browser_view` that named it. */
  profile: number;
  /** The profile's tab this frame paints: the other half of the filter. */
  tab: number;
  /** Monotonic per tab; a newer frame supersedes an older one. */
  seq: number;
  width: number;
  height: number;
  /** A full-quality frame: the first of a surface, a resize, an attach. */
  key: boolean;
  /** The page's own viewport, the space a gesture's point is sent in. **Not
   *  the frame's pixels**: the encode's raster sits between them. */
  page_width: number;
  page_height: number;
  /** The encoded pixels, untouched by the server. */
  bytes: Uint8Array;
}

/**
 * The browser's own client messages, as a page that draws the server's browser
 * sends them.
 *
 * **These are not core commands.** `browser_view` and `browser_tabs` answer
 * through replies of their own, and the rest are fire-and-forget assertions
 * about what this viewer is doing. Every client's connection carries them:
 * the page owns the viewer on every platform.
 */
export interface BrowserWire {
  /**
   * Attach this connection to one of a seat's browser tabs, as a viewer.
   *
   * Answers the profile and tab the server actually attached - a hand-off
   * that named no tab resolves to the seat's current one - or rejects with
   * the server's own sentence.
   */
  browserView(seat: SessionSlot, tab: number | null): Promise<BrowserAttach>;
  /**
   * Open the page a parked hand-off named, by its CDP target.
   *
   * **A number names a different tab after a host replacement**, so a
   * hand-off that outlived one is opened by page and refused by name when the
   * page is gone.
   */
  browserViewPage(seat: SessionSlot, target: string): Promise<BrowserAttach>;
  /**
   * Read a seat's profile tabs.
   *
   * **The ask is the subscription**: the answer is the rows as they stand,
   * and every change after it is pushed as a `browser_tabs`.
   */
  browserTabs(seat: SessionSlot): Promise<unknown>;
  /** Give the attached profile up: the takeover lowered. */
  browserDetach(): boolean;
  /** Take the controller role for the viewed surface, or give it back. */
  browserControl(take: boolean): boolean;
  /** Move the viewed page through its history. */
  browserNav(back: boolean): boolean;
  /** Lay the page out to this viewer's surface, in device pixels. */
  browserResize(width: number, height: number, scale: number): boolean;
}

/**
 * The terminal's own client messages, as a page that draws the server's
 * terminal sends them.
 *
 * **These are not core commands.** `terminal_view` answers through a reply of
 * its own, and the rest are assertions about what this viewer is doing. The
 * typed input is a binary frame ([`terminalInput`]), not JSON: keystrokes go
 * to the PTY as the bytes a person's keyboard would send.
 */
export interface TerminalWire {
  /**
   * Attach this connection to a seat's terminal, as a viewer.
   *
   * Answers the terminal it attached, or rejects with the server's own
   * sentence; the screen arrives as a `terminal_view` message first, then the
   * output frames.
   */
  terminalView(
    seat: SessionSlot,
    id: number | null,
    cols: number | null,
    rows: number | null,
  ): Promise<number>;
  /** Give the attached terminal up: the surface lowered. */
  terminalDetach(): boolean;
  /** The attached surface changed size, in columns and rows. */
  terminalResize(seat: SessionSlot, id: number, cols: number, rows: number): boolean;
  /** Stop or resume the byte stream; a resume repaints. */
  terminalPause(paused: boolean): boolean;
  /**
   * Take the person's control of the attached terminal, or give it back.
   * The change is pushed back to every viewer as a `terminal_control`.
   */
  terminalControl(seat: SessionSlot, id: number, take: boolean): boolean;
  /** One client input frame: the keystrokes, as bytes. */
  terminalInput(id: number, bytes: Uint8Array): boolean;
  /** Every terminal output frame, with the id it belongs to. */
  onTerminalFrame(listener: (frame: TerminalOutputFrame) => void): () => void;
}

/** The attach a `browser_view` answered with. */
export interface BrowserAttach {
  profile: string;
  tab: number;
}

/**
 * One attach's reply, narrowed once: the resolved pair, or the server's own
 * sentence for why it could not attach.
 */
function attachOf(body: unknown): BrowserAttach {
  if (typeof body !== 'object' || body === null) {
    throw new Error('the attach answered nothing this page can read');
  }
  const held = body as Record<string, unknown>;
  if (held['ok'] !== true) {
    throw new Error(
      typeof held['why'] === 'string' && held['why'] !== ''
        ? held['why']
        : 'the browser could not be opened',
    );
  }
  if (typeof held['profile'] !== 'string' || held['profile'] === '') {
    throw new Error('the attach named no profile');
  }
  if (typeof held['tab'] !== 'number' || !Number.isInteger(held['tab'])) {
    throw new Error('the attach named no tab');
  }
  return { profile: held['profile'], tab: held['tab'] };
}

/** One binary message, decoded as a browser frame, when it is one. */
function browserFrame(bytes: Uint8Array): BrowserFrame | null {
  // The kind tag, then the host's own 18-byte header, then the pixels.
  if (bytes.length < 19 || bytes[0] !== BROWSER_FRAME_TAG) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  return {
    profile: view.getUint16(1, true),
    tab: view.getUint16(3, true),
    seq: view.getUint32(5, true),
    width: view.getUint16(9, true),
    height: view.getUint16(11, true),
    key: bytes[14] === 1,
    page_width: view.getUint16(15, true),
    page_height: view.getUint16(17, true),
    bytes: bytes.subarray(19),
  };
}

/** One browser audio packet: its header and the interleaved i16 samples. */
interface BrowserAudioPacket {
  profile: number;
  tab: number;
  seq: number;
  sampleRate: number;
  channels: number;
  samples: Int16Array;
}

/**
 * One binary message, decoded as a browser audio packet, when it is a kind-2
 * frame.
 *
 * The header is the tag, the profile and tab u16s, the sequence and sample
 * rate u32s and the channel count u8; the tail is interleaved i16 LE samples.
 * A short header, an invalid rate or channel count, or an empty packet is
 * `null`, so the caller reports it rather than dropping it silently.
 */
export function browserAudioFrame(bytes: Uint8Array): BrowserAudioPacket | null {
  if (bytes.length < BROWSER_AUDIO_HEADER_BYTES || bytes[0] !== BROWSER_AUDIO_TAG) return null;
  const view = new DataView(bytes.buffer, bytes.byteOffset, bytes.byteLength);
  const sampleRate = view.getUint32(9, true);
  const channels = bytes[13] ?? 0;
  if (sampleRate <= 0 || channels <= 0) return null;
  const count = Math.floor((bytes.length - BROWSER_AUDIO_HEADER_BYTES) / 2);
  if (count <= 0) return null;
  const start = bytes.byteOffset + BROWSER_AUDIO_HEADER_BYTES;
  let samples: Int16Array;
  if (start % 2 === 0) {
    // The header is 14 bytes over the wire's ArrayBuffer, so a two-byte
    // aligned payload is the normal case and reads in place as a view.
    samples = new Int16Array(bytes.buffer, start, count);
  } else {
    // Reading through the DataView handles a slice that is not two-byte
    // aligned and the wire's little-endian order on any host.
    samples = new Int16Array(count);
    for (let at = 0; at < count; at += 1) {
      samples[at] = view.getInt16(BROWSER_AUDIO_HEADER_BYTES + at * 2, true);
    }
  }
  return {
    profile: view.getUint16(1, true),
    tab: view.getUint16(3, true),
    seq: view.getUint32(5, true),
    sampleRate,
    channels,
    samples,
  };
}

export { report } from './report';

export function connect(
  url: string,
  /** Ignored: the subscription promise needs no read timer. Kept until callers stop passing it. */
  _boundMs?: number,
  replyBoundMs: number = REPLY_BOUND_MS,
): Connection & BrowserWire & TerminalWire {
  const stores = new Stores();
  const settingsOwner: object = {};
  /**
   * The whole-read and patch rule (`wire/apply.ts`): only the three things
   * that are this connection's own are handed over.
   */
  const streams = new SubjectStreams({
    store: (subject) => stores.get(subject),
    refresh: (subject, options) => refresh(subject, options),
    report,
  });
  /**
   * What to ask for again on a reconnect, in the order it was first asked.
   *
   * `review` rides here for the same reason the role does: the read a page
   * wanted must survive the drop, and a review open that reconnects as an
   * ordinary record would label its base unverified for a check it never
   * asked for.
   */
  const held = new Map<
    string,
    { subject: Subject; answering: boolean; review: boolean; ask?: Ask }
  >();
  const listeners = new Set<(message: ServerMessage) => void>();
  /** The page's watchers of the link's inbound clock (`onHeard`). */
  const heardListeners = new Set<(at: number) => void>();
  const statuses = new Set<(status: ConnectionStatus) => void>();
  /** The page's viewers of the relayed frames: the phone's canvas. */
  const frameListeners = new Set<(frame: BrowserFrame) => void>();
  /** The page's terminal surfaces: one listener per open terminal. */
  const terminalListeners = new Set<(frame: TerminalOutputFrame) => void>();
  const pending = new Map<number, PendingReply>();
  /**
   * The subscribes that have gone and not been answered, keyed by the wire
   * ask id the server echoes on the answer.
   *
   * A refusal carries `what` and `why` and no subject, so this is what
   * attributes one - by the ask id it echoes, never by position. Refresh,
   * unsubscribe and release leave an outstanding entry alone: the cancelled
   * ask's own answer names it and removes exactly it.
   */
  const awaiting = new Map<number, { key: string; what: Subject }>();
  /**
   * The range asks in flight, keyed by the seat, epoch and bounds asked, with
   * the wire ask id each went out under.
   *
   * **One range, one frame.** The ordering gate and the seat store can both
   * ask for the identical stretch on the same answer; a second request rides
   * the frame already out instead of sending another. An entry leaves when
   * its answer or refusal lands, and with the socket that carried it.
   */
  const rangeAsks = new Map<string, { slot: SessionSlot; ask: number }>();
  /** The next wire ask id this connection mints; unique and monotonic from 1. */
  let nextAsk = 1;
  /** The page's watchers of ask lifecycle (`onAsk`). */
  const askListeners = new Set<(event: AskEvent) => void>();

  let socket: WebSocket | null = null;
  /**
   * The ordering gate of the connection that is open, or the last one that
   * was.
   *
   * Built with each socket rather than once, because its state is a stream's
   * and a reconnect's stream starts over; this reference is what lets an
   * unsubscribe outside the socket's own handler tell the current gate that
   * a seat has been let go.
   */
  let gate: StreamGate | null = null;
  let status: ConnectionStatus = 'connecting';
  /**
   * When a frame last arrived, for the page's silence line.
   *
   * Stamped at each open as well as on every frame: the open is the earliest
   * evidence there is, and a link that then carries nothing is measured from
   * the moment it could first have spoken rather than from a pre-drop frame.
   */
  let heardAt: number | null = null;

  /** The socket write-buffer mark above which a chunk send waits for drain. */
  const SEND_CHUNK_HIGH_WATER = 256 * 1024;
  /** How often a waiting chunk send rechecks the socket's write buffer. */
  const SEND_CHUNK_POLL_MS = 8;
  /** The longest one chunk send waits for buffer drain before timing out. */
  const SEND_CHUNK_TIMEOUT_MS = 30_000;
  /** The drain loop's timer and the socket it polls, or `null` when idle. */
  let drainTimer: ReturnType<typeof setInterval> | null = null;
  let drainSock: WebSocket | null = null;
  /** The chunk sends waiting for the write buffer to fall below the mark. */
  let drainWaiters: {
    resolve: (sent: boolean) => void;
    reject: (why: unknown) => void;
    deadline: number;
  }[] = [];

  /** Resolve every waiting chunk send with the same drain verdict. */
  function stopDrain(sent: boolean): void {
    if (drainTimer !== null) clearInterval(drainTimer);
    drainTimer = null;
    drainSock = null;
    const waiting = drainWaiters;
    drainWaiters = [];
    for (const waiter of waiting) waiter.resolve(sent);
  }

  /** One drain check: a drained buffer or a closed socket settles every waiter. */
  function drainTick(): void {
    const sock = drainSock;
    if (sock === null || sock !== socket || !isOpen()) {
      stopDrain(false);
      return;
    }
    if (sock.bufferedAmount <= SEND_CHUNK_HIGH_WATER) {
      stopDrain(true);
      return;
    }
    const now = Date.now();
    const waiting = drainWaiters;
    const keep: typeof drainWaiters = [];
    for (const waiter of waiting) {
      if (now >= waiter.deadline) waiter.reject(new ChunkDrainTimeout());
      else keep.push(waiter);
    }
    drainWaiters = keep;
    if (drainWaiters.length === 0) {
      if (drainTimer !== null) clearInterval(drainTimer);
      drainTimer = null;
      drainSock = null;
    }
  }

  /**
   * Stamp the link and tell its watchers, which is what makes the stamp
   * observable to a page rather than a value it has to poll.
   */
  function markHeard(at: number): void {
    heardAt = at;
    for (const fn of heardListeners) {
      try {
        fn(at);
      } catch (why) {
        report('a heard listener threw', why);
      }
    }
  }
  let settings: ClientSettings | null = null;
  let protocolSkew: Skew | null = null;
  /** The greeting's own number, kept whether or not it skews. */
  let greetingProtocol: number | null = null;
  /**
   * Whether THIS connection has greeted.
   *
   * **`greetingProtocol` outlives a drop**, because the footer draws the last
   * server's number; a probe must not. A page on v20 whose server is rolled
   * back to v19 while it sleeps would otherwise treat the stale 20 as the
   * reconnected server's answer, and a return would probe a v19 socket.
   */
  let greeted = false;
  /**
   * The seat this client has on screen, re-sent on every reconnect.
   *
   * The server's showing is per connection, and a drop ends it; `null` is
   * "nothing of mine is on screen" rather than "not attached".
   */
  let shown: SessionSlot | null = null;
  /** The enrolment this connection claimed, re-sent on every open. */
  let claimedEnrolment: { enrolment: string; purpose: string } | null = null;
  let nextReplyId = 1;
  /** The wire sequence the viewer's gestures carry, minted per connection. */
  let inputSeq = 0;
  let retry: ReturnType<typeof setTimeout> | null = null;
  let retryDelay = RETRY_MS;
  /**
   * The connection's own timers: the quiet before a probe, the deadline of
   * the probe that is out, and the bound on the dial.
   *
   * **They belong to the socket they were armed for**, so the drop path
   * clears them - a late deadline from a replaced socket must not close the
   * live one that replaced it.
   */
  let quiet: ReturnType<typeof setTimeout> | null = null;
  let dead: ReturnType<typeof setTimeout> | null = null;
  let dial: ReturnType<typeof setTimeout> | null = null;
  /**
   * The open socket's own drop path, so a deadline can report the drop
   * without waiting for an event that may never come: a half-open peer never
   * answers the closing handshake, and the browser fires `onclose` only when
   * the connection actually closes.
   */
  let currentDrop: (() => void) | null = null;
  /**
   * The connection object this factory hands out, so `deliver` can name it as
   * the ledger's owner before the object is built. Assigned before `open()`
   * and before any frame can arrive.
   */
  let connection: Connection | null = null;

  /** The one place openness is decided, so no two callers can disagree. */
  function isOpen(): boolean {
    return status === 'open' && socket !== null && socket.readyState === WebSocket.OPEN;
  }

  function move(next: ConnectionStatus): void {
    if (status === next) return;
    status = next;
    // A dropped socket takes every ask answer with it, so the ledger's
    // pending asks go with the link they were sent on.
    if (next !== 'open' && connection !== null) dropAsks(connection);
    for (const fn of statuses) fn(next);
  }

  function clearLiveness(): void {
    if (quiet !== null) clearTimeout(quiet);
    if (dead !== null) clearTimeout(dead);
    if (dial !== null) clearTimeout(dial);
    quiet = null;
    dead = null;
    dial = null;
  }

  /**
   * Whether the greeted server speaks the protocol that added `ping`.
   *
   * Optimistic before a greeting: the timed beat is 15 s out, and a server
   * that has sent nothing by then is not one whose greeting will change the
   * answer.
   */
  function speaksLiveness(): boolean {
    return !greeted || greetingProtocol === null || greetingProtocol >= LIVENESS_PROTOCOL;
  }

  /**
   * The page's own probe, on a return.
   *
   * **Only a server KNOWN to answer it.** A return can land before the
   * greeting has been read, and a pre-liveness server's answer to a probe is a
   * `client_message` error the refusal arm books on the oldest waiting
   * subscribe - so a store nobody touched would flip to refused.
   */
  function probeNow(): void {
    if (!greeted || greetingProtocol === null || greetingProtocol < LIVENESS_PROTOCOL) return;
    probe();
  }

  /** Arm the probe for a link that has been quiet since now. */
  function armQuiet(): void {
    clearLiveness();
    // **A server older than the probe is never asked**, so it owes no timer
    // either: a probe that returns unanswered would only keep the page's
    // clock awake for a question that cannot go out.
    if (!speaksLiveness()) return;
    quiet = setTimeout(probe, LIVENESS_EVERY_MS);
  }

  /**
   * Ask the server to prove the link is live now.
   *
   * The deadline is armed after the send, so a probe queued behind a busy
   * socket owes the peer nothing until it is on the wire. Expiry closes the
   * socket **and reports the drop itself**: a half-open peer never answers
   * the closing handshake, so `onclose` may not come for minutes.
   */
  function probe(): void {
    if (!isOpen()) return;
    // **A probe already out is not pushed out.** A person who returns every
    // few seconds would otherwise re-arm the deadline each time, and a dead
    // link would stay `open` for as long as they keep coming back - the exact
    // failure this cut exists to catch. The first ask stands.
    if (dead !== null) return;
    // **A server older than the probe cannot answer it**, and its error would
    // be booked as a subscribe refusal; the greeting already said so.
    if (!speaksLiveness()) return;
    clearLiveness();
    // **The socket this probe was asked on, never a replacement.** A late
    // deadline that read the module's current socket would close the
    // connection that replaced the one it belonged to.
    const asked = socket;
    sendNow({ kind: 'ping' });
    dead = setTimeout(() => {
      dead = null;
      const gone = asked;
      if (gone === null) return;
      gone.close();
      // **The drop is reported here, not by the socket's own event.** A
      // half-open peer never answers the closing handshake, so its `onclose`
      // may not fire for minutes - the page would spend them drawing a dead
      // link as open. A late close event from `gone` finds `socket` no
      // longer itself and is ignored.
      if (gone === socket) currentDrop?.();
    }, LIVENESS_DEAD_MS);
  }

  function sendNow(message: ClientMessage): void {
    if (!isOpen()) throw new Error('the socket is not open');
    socket?.send(JSON.stringify(message));
    // **The write's own mark (#2513).** Taken after the send, so the gap a
    // switch pays is measured to the frame leaving this side. A held
    // subscription is not the browser role's declare - this client has no
    // such role - so the flag is false.
    if (message.kind === 'subscribe') noteSubscribe(message.what, false);
  }

  function failPending(why: string): void {
    for (const { reject, timer } of pending.values()) {
      if (timer !== undefined) clearTimeout(timer);
      reject(new Error(why));
    }
    pending.clear();
  }

  /**
   * One update into the stores it belongs to.
   *
   * A seat's update goes to that seat's store, and to the home store when the
   * home's covering rule (`wire/fleet.ts`) says the snapshot can carry its
   * change. That rule is narrower than the server's delivery: a keyless
   * update reaches every home subscriber, and only the ones with a home field
   * are worth a read.
   */
  function route(update: SessionUpdate): void {
    if (connection !== null) journalUpdate(connection, update);
    const slot = slotOf(update);
    if (slot !== null) stores.get({ session: slot })?.push(update);
    if (coversHome(update)) stores.get('home')?.push(update);
  }

  /**
   * Tell the page's ask listeners one event; one throwing must not silence
   * the listeners behind it.
   */
  function emitAsk(event: AskEvent): void {
    for (const fn of askListeners) {
      try {
        fn(event);
      } catch (why) {
        report('an ask listener threw', why);
      }
    }
  }

  /**
   * A refusal, given to the store the ask belongs to.
   *
   * `Error` carries `what` and `why` and no subject, so the subject comes
   * from the awaiting entry the error named by its ask id - or, for a
   * `client_message` error that names none, the oldest entry still waiting.
   */
  function refuse(why: string, entry: { key: string; what: Subject }): Subject | null {
    const { key, what } = entry;
    const store = stores.byKey(key);
    if (store === undefined) {
      report(`the server refused ${key}, which this client no longer holds`, why);
      return null;
    }
    // A refusal is an answer: nothing is owed on that subject any more.
    // **A refusal the store already holds is not news.** A page that asks a
    // refused subject again on a beat meets the same words every time, and
    // reporting them again would warn once per retry for no new information.
    const held = store.state();
    if (held.kind !== 'refused' || held.why !== why) {
      store.refuse(why);
      report(`the subscription to ${key} was refused`, why);
    }
    // **A refused subject's gap ends with it.** Left behind, the entry says a
    // whole read is still in flight for a subject that will never answer, and
    // the next real gap's ask is swallowed for the connection's life.
    streams.end(what);
    return what;
  }

  /**
   * How many subscriptions the server holds for each subject on this
   * connection.
   *
   * **It is the wire's count, not the stores'**: a reconnect asks each
   * subscription exactly once, and two things ask on an open - the
   * connection's loop for the subjects it holds, and the page's `relist` for
   * the seat it has on screen, which puts that seat back in the held list as
   * it asks. This is how the loop knows what has already asked, and how
   * `release` knows what is left to give back.
   */
  const subscribed = new Map<string, number>();

  /** One subscribe on the wire, remembered as outstanding until it is answered. */
  function askFor(
    what: Subject,
    answering: boolean,
    review = false,
    reason: Ask = 'refresh',
    replaces = false,
  ): void {
    // **The ask goes on the record before the frame does** (row aa9ff6bf), so
    // the snapshot that answers it can name why the page asked. A replacing
    // ask (a refresh or relist, which unsubscribe first) supersedes the
    // outstanding one instead of queueing behind it.
    const key = subjectKey(what);
    if (replaces) replaceAsk(key, reason);
    else noteAsk(key, reason);
    const ask = nextAsk;
    nextAsk += 1;
    sendNow({ kind: 'subscribe', what, answering, review, ask });
    awaiting.set(ask, { key, what });
    const seat = seatOfSubject(what);
    if (seat !== null) {
      gate?.askSent(seat, ask);
      emitAsk({ seat, ask, kind: 'subscribe', state: 'sent' });
    }
    subscribed.set(key, (subscribed.get(key) ?? 0) + 1);
  }

  /**
   * Send one `seat_range` frame with the next ask id, telling the gate and
   * the page's ask listeners that the ask went out.
   *
   * A request for the identical range while one is still unanswered reports
   * true without a second frame or a second ask event: the answer already on
   * its way serves both askers.
   */
  function sendRange(slot: SessionSlot, epoch: string | null, from: number, to: number): boolean {
    if (!isOpen()) return false;
    const key = rangeKey(slot, epoch, from, to);
    if (rangeAsks.has(key)) return true;
    const ask = nextAsk;
    nextAsk += 1;
    const entry = { slot, ask };
    rangeAsks.set(key, entry);
    try {
      sendNow({ kind: 'seat_range', slot, epoch, from, to, ask });
    } catch (why) {
      if (rangeAsks.get(key) === entry) rangeAsks.delete(key);
      throw why;
    }
    gate?.rangeAskSent(slot, ask);
    emitAsk({ seat: slot, ask, kind: 'range', state: 'sent' });
    return true;
  }

  /**
   * Clear the in-flight range ask a `seat_frames` answer or a `seat_range`
   * refusal settles.
   *
   * The answer names the ask it answers, so only that range ask is spent; an
   * error that names no ask cannot be matched to one range and spends every
   * range ask on the seat it names (or every range ask, naming no seat).
   */
  function settleRange(message: ServerMessage): void {
    if (message.kind === 'seat_frames') {
      if (typeof message.ask !== 'number' || message.ask <= 0) return;
      const ask = message.ask;
      for (const [key, entry] of [...rangeAsks]) {
        if (entry.ask === ask) rangeAsks.delete(key);
      }
      return;
    }
    if (message.kind !== 'error' || message.what !== 'seat_range') return;
    const ask = typeof message.ask === 'number' && message.ask > 0 ? message.ask : null;
    const seat = message.seat ?? null;
    for (const [key, entry] of [...rangeAsks]) {
      if (ask !== null ? entry.ask === ask : seat === null || sameSeat(entry.slot, seat)) {
        rangeAsks.delete(key);
      }
    }
  }

  function handle(message: ServerMessage): (() => void) | void {
    switch (message.kind) {
      // **The liveness answer, drawn by nothing.** The transport cleared its
      // deadline in `onmessage` before this ran; a page has no row for it.
      case 'pong':
        return;
      case 'greeting': {
        settings = settingsFrom(message.settings);
        // Recorded on every greeting rather than only the first: a page left
        // open across a forge upgrade reconnects with a different pair, and
        // the surfaces draw the notice from here. Nothing refuses.
        protocolSkew = skewOf(message);
        greetingProtocol = typeof message.version === 'number' ? message.version : null;
        greeted = true;
        // The greeting decides whether a quiet probe will ever be asked: an
        // older server leaves no quiet timer armed.
        armQuiet();
        // **The claim is a v40 message, and the greeting decides.** A server
        // below that version answers it as one it does not know, and the
        // refusal is booked on a subscription still waiting for its own
        // answer - so the claim is sent from here, never from the open, and a
        // held claim against an older server is dropped with a warning.
        if (claimedEnrolment !== null) {
          if (greetingProtocol !== null && greetingProtocol >= VAULT_ENROLMENT_CLAIM_PROTOCOL) {
            sendNow({
              kind: 'vault_enrolment_claim',
              enrolment: claimedEnrolment.enrolment,
              purpose: claimedEnrolment.purpose,
            });
          } else {
            report('the server does not speak the vault enrolment claim', greetingProtocol);
          }
        }
        return;
      }
      case 'settings':
        takeSettings(message.document, settingsOwner);
        return;
      case 'snapshot': {
        // **A pushed record answers no ask.** Its identity was checked at the
        // boundary; it seeds the stream and reaches the listeners as the
        // current full record, spending no awaiting entry.
        if (message.push === undefined) {
          // **The answer names the ask it answers.** An ask id this side does
          // not know is reported rather than matched to another outstanding
          // ask by position; the snapshot still reaches the stream and the
          // listeners.
          const ask = typeof message.ask === 'number' ? message.ask : null;
          if (ask === null || !awaiting.has(ask)) {
            report('a snapshot arrived for an ask this client cannot account for', {
              subject: message.subject,
              ask: message.ask,
            });
          } else {
            awaiting.delete(ask);
          }
        }
        // The shared rule seeds the record and its version, and ends any
        // resync the subject was waiting on: this IS the read that gap asked
        // for.
        streams.snapshot(message.subject, message.version, message.data);
        return;
      }
      case 'patch':
        streams.patch(message.subject, message.version, message.data);
        return;
      case 'update':
        route(message.update);
        return;
      case 'reply': {
        const waiting = pending.get(message.reply_to);
        if (waiting === undefined) {
          // The two sides disagree about the reply space: nothing this
          // client asked for is waiting on that id.
          report(
            `a reply arrived for id ${message.reply_to}, which nothing is waiting on`,
            message,
          );
          return;
        }
        pending.delete(message.reply_to);
        if (waiting.timer !== undefined) clearTimeout(waiting.timer);
        waiting.resolve(message.body);
        return;
      }
      case 'error':
        if (message.what === 'subscribe' || message.what === 'client_message') {
          // **An unknown subject comes back as `client_message`**, because the
          // server could not read the frame that named it; with no ask echoed
          // the refused subscription is the oldest one still waiting.
          //
          // **A `ping` is another frame this arm can swallow by mistake.** An
          // older server answers a probe with `client_message`, and with a
          // subscribe still waiting that refusal would be booked on it - the
          // page flips a healthy store to refused every quiet spell. Nothing
          // here can tell the two apart from the frame alone, so the version
          // skew is where it stops; a probe sent only to a server that can
          // answer it is the fix, not this arm.
          //
          // **The answer is matched by the ask id the error echoes.** A
          // subscribe error without one is reported and ignored; only a
          // `client_message` error falls back to the oldest awaiting entry.
          const ask = typeof message.ask === 'number' ? message.ask : null;
          let id: number | null = null;
          let entry: { key: string; what: Subject } | undefined;
          if (ask !== null) {
            entry = awaiting.get(ask);
            if (entry !== undefined) {
              awaiting.delete(ask);
              id = ask;
            }
          } else if (message.what === 'client_message') {
            const oldest = awaiting.keys().next();
            if (!oldest.done) {
              entry = awaiting.get(oldest.value);
              awaiting.delete(oldest.value);
              id = oldest.value;
            }
          }
          if (entry === undefined || id === null) {
            report('the server refused a subscribe this client cannot account for', {
              what: message.what,
              why: message.why,
              ask: message.ask,
            });
            return;
          }
          const seat = seatOfSubject(entry.what);
          // **The released-before-answer sentence is bookkeeping, not a
          // refusal.** The server sends it when a refresh or an unsubscribe
          // cancels the superseded read; that ask is marked lost so the
          // ordering layers drop its mark and nothing else, no store is
          // refused, and the frame still reaches listeners through the normal
          // fanout.
          if (message.why === RELEASED_BEFORE_ANSWER) {
            if (seat !== null) {
              gate?.askLost(seat, id);
              emitAsk({ seat, ask: id, kind: 'subscribe', state: 'lost' });
            }
            return;
          }
          const refused = refuse(message.why, entry);
          if (refused !== null) message.subject = refused;
          if (seat === null) return;
          // **The loss is reported after the refusal reaches the page.** A
          // page's lost handler serves a latched want, and the error frame's
          // own arm is what clears that want for a refused seat; reporting
          // the loss first served the want into the seat the server had just
          // refused. The frame has reached the listeners when this runs.
          return () => {
            gate?.askLost(seat, id);
            emitAsk({ seat, ask: id, kind: 'subscribe', state: 'lost' });
          };
        } else {
          report(`the server refused a ${message.what}`, { why: message.why, seat: message.seat });
        }
        return;
      // `page` is the conversation's and `settled_turns` its turn-end delta;
      // `commit_diff` the review canvas': a surface that draws one reads it
      // from `onMessage`.
      case 'page':
      case 'settled_turns':
      case 'commit_diff':
      case 'file_content':
      case 'document_read':
        return;
      // The browser's own messages are the canvas viewer's: this connection
      // knows them and draws none of them itself.
      case 'browser_view':
      case 'browser_nav_state':
      case 'browser_surface_failed':
      case 'browser_tabs':
      case 'browser_file_dialog':
      case 'browser_download':
        return;
      // `seat_frames` is the conversation's too, and the same way: a repaired
      // stretch folds through the chat's own listener, so this switch knows
      // the frame and draws nothing of it. Reported as unknown it would read
      // as a frame the client could not draw - which is exactly what the
      // report below is for.
      case 'seat_frames':
        return;
      // **The terminal surface's own subscriber draws the repaint.** The
      // switch knows the frame so it is not reported as one the client cannot
      // draw - a false report on every attach and resume.
      case 'terminal_view':
      case 'terminal_control':
        return;
      // A frame whose kind this client does not know is REPORTED rather than
      // dropped in silence: a message that arrived and drew nothing is
      // indistinguishable from one that never arrived.
      default:
        report('the server sent a frame this client does not know', message);
        return;
    }
  }

  function open(): void {
    retry = null;
    if (status === 'closed') return;
    // A new dial starts ungreeted, whatever the last connection said.
    greeted = false;

    let next: WebSocket;
    try {
      next = new WebSocket(declaringCompression(url));
    } catch (error) {
      // An address the constructor will not take is not one a retry will
      // take either, but a retry is what keeps the connection trying when
      // the failure was transient - and without this the timer's throw would
      // leave the status saying `connecting` with nothing in flight.
      report(`could not open ${url}`, error);
      move('connecting');
      scheduleRetry();
      return;
    }
    // Frames arrive as their bytes, not as a Blob: a canvas draws the bytes.
    next.binaryType = 'arraybuffer';
    socket = next;
    // **A dial that never completes is abandoned**, exactly as a refused one
    // is: the retry loop is the answer to both. `onclose` may never fire for
    // a handshake the peer accepted and stalled, so the drop runs here - the
    // same reason the liveness deadline reports its own.
    dial = setTimeout(() => {
      dial = null;
      if (next !== socket) return;
      next.close();
      currentDrop?.();
    }, DIAL_BOUND_MS);

    next.onopen = () => {
      if (next !== socket) return;
      // Before the status moves: a listener that draws on `open` reads this.
      markHeard(Date.now());
      subscribed.clear();
      // **The run is named before any seat is drawn.** A reconnect's seat
      // answer can beat the home answer that names the server run a stored
      // take is proved against; applied against an unknown run, the page's
      // own carried landing is refused and nothing retries it. The status is
      // taken here and ANNOUNCED after the home's ask, because the listeners
      // a move feeds include the shown seat's re-attach: answers keep ask
      // order, so the home must be on the wire first.
      status = 'open';
      // **A want asked for while the socket was down names its own reason**
      // when it is finally sent: the held entry keeps the ask the page made,
      // so a delayed open is not relabelled a reconnect (#aa9ff6bf).
      const home = held.get('home');
      if (home !== undefined) {
        askFor(home.subject, home.answering, home.review, home.ask ?? 'resubscribe');
      }
      for (const fn of statuses) fn('open');
      retryDelay = RETRY_MS;
      // A fresh link starts its quiet here: no probe is out and nothing has
      // been heard, so the first one is 15 s away.
      armQuiet();
      for (const { subject, answering, review, ask } of [...held.values()]) {
        // **A seat here was opened while the socket was DOWN.** `onclose`
        // takes the seats the old connection carried out of this list, so a
        // visited seat is never re-asked by a resume - `session/live.ts`
        // re-attaches the shown one on the status change, and the rest
        // re-attach on their next click. What is left is a seat the reader
        // opened during the drop, whose first answer is still owed.
        //
        // Once per subscription, which is how many times the server was asked
        // before the drop: one unsubscribe drops one of its entries, so
        // re-asking once for a subject held twice would leave its count lower
        // than this side's, and a later unsubscribe would take the subject
        // away from a caller still drawing it. What this connection has
        // already asked - the shown seat, re-attached above - is not asked
        // again.
        const already = subscribed.get(subjectKey(subject)) ?? 0;
        for (let remaining = stores.count(subject) - already; remaining > 0; remaining -= 1) {
          askFor(subject, answering, review, ask ?? 'resubscribe');
        }
      }
      if (shown !== null) sendNow({ kind: 'showing', seat: shown });
    };

    // **The ordering gate, and what it feeds.** Every consumer of this
    // connection reads through `deliver`, so a frame held above a hole is
    // held for all of them at once - the connection's own handling and the
    // pages' listeners alike (`session/stream`).
    const deliver = (message: ServerMessage): void => {
      // Retire the ask this answers before any listener reads the token, so
      // every Chat sees the same ownership answer for the message.
      if (connection !== null) retireFor(connection, message);
      let after: (() => void) | null = null;
      try {
        after = handle(message) ?? null;
      } catch (why) {
        // A frame that parses but is not the shape this client expects lands
        // here rather than out of the handler, where it would take the frames
        // after it and the listeners after it.
        report('a frame this client could not handle', why);
      }
      for (const fn of listeners) {
        // One page's listener throwing must not silence the pages after it.
        try {
          fn(message);
        } catch (why) {
          report('a message listener threw', why);
        }
      }
      if (after !== null) after();
    };
    const opened = new StreamGate({
      ask: (slot, epoch, from, to) => sendRange(slot, epoch, from, to),
      emit: (messages) => {
        for (const message of messages) deliver(message);
      },
      follows: (slot) => held.has(subjectKey({ session: slot })),
    });
    gate = opened;

    /**
     * **One inbound queue, so a compressed frame is inflated before the
     * frames behind it are delivered** (#2560). A text stream stays the
     * synchronous path it has always been; the queue exists only while an
     * inflated frame is still being read, which is the one case where a frame
     * arrives as a promise rather than as itself.
     */
    let pending: Promise<void> | null = null;
    let queued = 0;
    const release = (): void => {
      queued -= 1;
      if (queued === 0) pending = null;
    };
    const enqueue = (work: () => void | Promise<void>): void => {
      // **Queued work belongs to the socket that carried it** (#2560): a
      // reconnect replaces `socket` while frames still wait behind an
      // inflate, and the queue outlives the drop. The check is at run time
      // because that is when the socket can have changed.
      const guarded = (): void | Promise<void> => {
        if (next !== socket) return;
        return work();
      };
      if (pending === null) {
        const outcome = guarded();
        if (outcome instanceof Promise) {
          queued = 1;
          pending = outcome.then(release, (why: unknown) => {
            release();
            report('an inbound frame could not be read', why);
          });
        }
        return;
      }
      queued += 1;
      const step = pending.then(guarded, guarded);
      pending = step.then(release, (why: unknown) => {
        release();
        report('an inbound frame could not be read', why);
      });
    };

    /** One frame, narrowed and handed to every reader in the socket's order. */
    const accept = (data: unknown): void | Promise<void> => {
      if (data instanceof ArrayBuffer) {
        const bytes = new Uint8Array(data);
        if (bytes[0] === COMPRESSED_JSON_TAG) {
          return inflate(bytes.subarray(1), MAX_INFLATED_BYTES).then(
            (text) => {
              // **A frame that outlived its socket is not the new one's to
              // deliver** (#2560): the inflate is the one async step on the
              // inbound path, and a reconnect may have replaced the socket
              // while it ran.
              if (next !== socket) return;
              acceptText(text);
            },
            (why: unknown) => {
              if (next !== socket) return;
              // **A frame this client cannot inflate is a stream it cannot
              // read.** Whatever asked for it - a page, a record, an update -
              // would wait on an answer that died here, so the socket is
              // dropped and the reconnect's own asks are the recovery: the
              // conversation clears its page in flight on the status change
              // and re-reads the record. The payload is gone, so the seat it
              // belonged to cannot be named; the kind and the size can.
              report('a compressed frame did not inflate', {
                kind: COMPRESSED_JSON_TAG,
                bytes: bytes.byteLength,
                why,
              });
              // The socket is closed before the drop, as the dial bound does:
              // `dropped` schedules the retry but leaves the socket itself
              // open.
              next.close();
              dropped();
            },
          );
        }
        // **A binary message is a terminal's output or a relayed browser
        // frame.** The kind tag decides, and a frame of neither kind is
        // reported rather than dropped.
        const terminal = terminalOutputFrame(bytes);
        if (terminal !== null) {
          for (const fn of terminalListeners) {
            try {
              fn(terminal);
            } catch (why) {
              report('a terminal frame listener threw', why);
            }
          }
          return;
        }
        const frame = browserFrame(bytes);
        if (frame !== null) {
          for (const fn of frameListeners) {
            try {
              fn(frame);
            } catch (why) {
              report('a browser frame listener threw', why);
            }
          }
          return;
        }
        if (bytes[0] === BROWSER_AUDIO_TAG) {
          const packet = browserAudioFrame(bytes);
          if (packet === null) {
            report('a browser audio frame could not be read', bytes.byteLength);
            return;
          }
          playSamples(packet.samples, packet.sampleRate, packet.channels);
          return;
        }
        // **A binary frame this page cannot read is said**, not dropped:
        // an unknown kind or a short header would otherwise vanish with no
        // trace at all.
        report('a binary frame was not a browser frame', bytes.byteLength);
        return;
      }
      if (typeof data !== 'string') {
        report('the server sent a frame this client could not read', data);
        return;
      }
      acceptText(data);
    };

    /** A JSON frame: parsed once at the boundary, then delivered. */
    const acceptText = (raw: string): void => {
      let message: ServerMessage;
      try {
        // The boundary: a frame is narrowed once, here, rather than by each
        // reader. A frame this client cannot read is reported rather than
        // thrown, because a throw out of this handler would take every frame
        // after it as well.
        const at = performance.now();
        message = JSON.parse(raw) as ServerMessage;
        // **A wire snapshot carries exactly one of `ask` and `push`.** A
        // both/neither frame is reported and dropped: it is not the read that
        // gap asked for, not a push, and nothing here can say which ask or
        // store it belonged to. A push marker that is neither `session` nor
        // `replacement` is unknown and dropped here too, before `noteSnapshot`
        // and delivery, so it is never marked as a snapshot or handed on; the
        // stream gate and the live seat each pass or ignore it on their own.
        if (message.kind === 'snapshot') {
          const hasAsk = message.ask !== undefined;
          const hasPush = message.push !== undefined;
          if (hasAsk === hasPush) {
            report(
              hasAsk
                ? 'a snapshot carried both an ask and a push'
                : 'a snapshot carried neither an ask nor a push',
              { subject: message.subject, ask: message.ask, push: message.push },
            );
            return;
          }
          if (hasPush && !isSnapshotPush(message.push)) {
            report('a snapshot carried an unknown push marker', {
              subject: message.subject,
              ask: message.ask,
              push: message.push,
            });
            return;
          }
          // **The parse's own mark (#2513).** A large snapshot's parse is a
          // main-thread cost between a click and its subscribe's answer, so
          // the record carries the frame's length, the time the parse took,
          // and whether this frame was a server push. **A parsed frame is a
          // wire frame here**: this transport has no stored record to hand
          // over (#aa9ff6bf). This branch runs only for a kind-'snapshot'
          // message, and says so (#193d9eac).
          noteSnapshot(
            message.subject,
            raw.length,
            performance.now() - at,
            'wire',
            'snapshot',
            hasPush,
          );
        }
      } catch (why) {
        report('the server sent a frame this client could not read', why);
        return;
      }
      // **One ordered stream, for every reader.** The seat store, the chat
      // fold and this connection's own bookkeeping all consume the frames,
      // so the ordering lives here rather than in any one of them: a hole
      // holds the frames above it until its repair lands, and every reader
      // sees the same sequence (`session/stream`).
      const delivered = opened.inbound(message);
      // **The raw answer settles a coalesced range ask before its frames are
      // delivered**: the gate consumes a `seat_frames` answer into the frames
      // it repairs, so the ask it answers is named on this message only.
      settleRange(message);
      for (const ordered of delivered) {
        deliver(ordered);
      }
    };

    next.onmessage = (event) => {
      if (next !== socket) return;
      markHeard(Date.now());
      // **Any inbound frame answers the probe**, whatever it carried: the
      // pong exists to guarantee one arrives, and a frame already flowing
      // proves the same.
      armQuiet();
      enqueue(() => accept(event.data));
    };

    /**
     * The connection this socket carried is gone, whether the browser said
     * so or the liveness deadline did.
     */
    const dropped = (): void => {
      if (next !== socket) return;
      clearLiveness();
      socket = null;
      stopDrain(false);
      currentDrop = null;
      // **The greeting died with the connection.** The footer keeps its
      // number; a probe must wait for the next server to say what it speaks.
      greeted = false;
      // A dropped socket's holds die with it: the reconnect's answer is the
      // whole record, and the numbers start wherever it says. No answer to an
      // outstanding ask can arrive on the dead socket, so `reset` discards
      // every stream and its pending ask marks with it.
      opened.reset();
      // **Every ask still outstanding on this socket is lost.** The reconnect
      // asks again, so leaving them queued would put stale entries in front of
      // the live ones; both ordering layers drop their marks by ask id.
      for (const [ask, entry] of awaiting) {
        const seat = seatOfSubject(entry.what);
        if (seat !== null) emitAsk({ seat, ask, kind: 'subscribe', state: 'lost' });
      }
      awaiting.clear();
      // The range asks in flight went with the asks they were minted for.
      rangeAsks.clear();
      gate?.asksLost();
      if (status === 'closed') return;
      move('connecting');
      // A command that was in flight has no answer coming: the reply died
      // with the connection that would have carried it.
      failPending('the socket dropped before answering');
      // A drop ends every resync with it: the reconnect asks for the whole
      // read the gap wanted, so a waiting entry would only suppress the next
      // gap's ask.
      streams.reset();
      // **The drop took every server-side subscription with it.** The seat
      // subjects are the client's own to re-open - `session/live.ts`
      // re-attaches the shown one - so they leave this list here; the home
      // and each project's board are re-asked by `onopen` like any other
      // record subject.
      for (const [key, entry] of [...held.entries()]) {
        if (seatOfSubject(entry.subject) !== null) held.delete(key);
      }
      scheduleRetry();
    };
    next.onclose = dropped;
    currentDrop = dropped;

    // An error is always followed by a close, which is where the retry is
    // scheduled - this reports it, because a socket that keeps failing is
    // otherwise indistinguishable from one that is merely slow.
    next.onerror = (event) => {
      if (next !== socket) return;
      report(`the socket to ${url} failed`, event);
    };
  }

  function scheduleRetry(): void {
    retry = setTimeout(open, retryDelay);
    retryDelay = Math.min(retryDelay * 2, MAX_RETRY_MS);
  }

  function subscribe(
    what: Subject,
    options?: { answering?: boolean; review?: boolean; ask?: Ask },
  ): Store {
    if (status === 'closed') {
      // Nothing replays a subscribe made after the socket went, so a live
      // store here would promise a snapshot that is never coming.
      return stores.refused(what, 'this connection is closed');
    }

    const answering = options?.answering ?? false;
    const review = options?.review ?? false;
    const ask = options?.ask ?? 'open';
    const key = subjectKey(what);
    const store = stores.open(what);

    const existing = held.get(key);
    if (existing === undefined) {
      held.set(key, { subject: what, answering, review, ask });
    } else {
      if (answering) {
        // The core's stream only ever escalates, so a later answering
        // subscribe raises the role the reconnect re-establishes.
        existing.answering = true;
      }
      // **The review read follows the page, so it is last-ask-wins.** A page
      // that let its review read go must be able to take the declaration
      // back; the role only rises, this one does not.
      existing.review = review;
      // The last page intent is what a reconnect replay should name.
      existing.ask = ask;
    }

    if (isOpen()) {
      const declaration = held.get(key);
      askFor(
        what,
        declaration?.answering ?? answering,
        declaration?.review ?? review,
        declaration?.ask ?? ask,
      );
    }
    return store;
  }

  function unsubscribe(what: Subject): void {
    if (stores.get(what) === undefined) return;
    const last = stores.close(what);
    const key = subjectKey(what);
    if (last) held.delete(key);
    streams.end(what);
    // **One entry per call, and only while this connection holds one.** A
    // dropped socket took the server's entries with it, so a seat released
    // after a resume - before its click re-attached it - has nothing to give
    // back; sending anyway would be silent on the wire and would leave this
    // side's count claiming a subscription the server never had, which the
    // next release and the next resume would both act on.
    const open = subscribed.get(key) ?? 0;
    if (open > 0) {
      if (open === 1) subscribed.delete(key);
      else subscribed.set(key, open - 1);
      if (isOpen()) sendNow({ kind: 'unsubscribe', what });
    }
    if (last) {
      // And the gate stops sequencing it: a left seat's news passes through
      // rather than opening a hole over a history nobody is reading.
      const seat = seatOfSubject(what);
      if (seat !== null) gate?.releaseSeat(seat);
    }
  }

  /**
   * Whether the held list carries a subject: the reconnect's own account.
   *
   * **The list is the answer, not the store.** A want enters it on
   * `subscribe`/`relist` and leaves it on the last unsubscribe or a release; a
   * seat leaves it with the socket that carried it (`dropped` takes the seats
   * out, and `session/live.ts` re-attaches the shown one), while every other
   * subject stays because `onopen` re-asks it. A closed connection holds
   * nothing at all: nothing replays a subscribe made after the socket went.
   */
  function holds(what: Subject): boolean {
    return status !== 'closed' && held.has(subjectKey(what));
  }

  /**
   * Give a subject back entirely: every store reader, and every server
   * subscription this connection holds for it.
   *
   * **The count is the wire's.** See [`Connection.release`].
   */
  function release(what: Subject): void {
    const key = subjectKey(what);
    // **The outstanding ask stays until its answer lands.** The answer names
    // its ask id, so a refusal or released sentence that lands after the
    // release removes exactly that entry and finds no store, which is the
    // right home for it.
    while (stores.get(what) !== undefined) stores.close(what);
    streams.end(what);
    const open = subscribed.get(key) ?? 0;
    subscribed.delete(key);
    held.delete(key);
    if (isOpen()) {
      for (let left = open; left > 0; left -= 1) sendNow({ kind: 'unsubscribe', what });
    }
    // The gate stops sequencing it: a released seat's news passes through
    // rather than opening a hole over a history nobody is reading.
    const seat = seatOfSubject(what);
    if (seat !== null) gate?.releaseSeat(seat);
  }

  /**
   * Open or close the seat on screen, as the route sees it.
   *
   * The server spends a seat's marks on this message and never on a
   * subscription, so it is the only thing that says the reader is looking.
   */
  function showing(seat: SessionSlot | null): void {
    shown = seat;
    if (isOpen()) sendNow({ kind: 'showing', seat });
  }

  /**
   * Claim this connection as one holding an enrolment, so a rotation reaches
   * it and no other. Remembered and re-sent on every reconnect.
   */
  function claimVaultEnrolment(enrolment: string, purpose: string): void {
    claimedEnrolment = { enrolment, purpose };
    // **A greeting decides, not the open.** The claim is a v40 message; a
    // v39 server answers it as unknown and the refusal lands on a
    // subscription still waiting for its answer. Before a greeting there is
    // nothing to decide, and the greeting sends it.
    if (!isOpen() || !greeted || greetingProtocol === null) return;
    if (greetingProtocol < VAULT_ENROLMENT_CLAIM_PROTOCOL) {
      report('the server does not speak the vault enrolment claim', greetingProtocol);
      return;
    }
    sendNow({ kind: 'vault_enrolment_claim', enrolment, purpose });
  }

  /**
   * Ask again for a subject whose store this client still holds.
   *
   * **A subscription's two halves die differently.** A socket drop takes the
   * server's half and leaves the store here open; asking again through
   * `subscribe` would open a second store, and its count would drift away
   * from the server's. This re-asks with the role the seat already declared,
   * and puts the subject back in the list a reconnect re-asks.
   */
  function relist(what: Subject, options?: { answering?: boolean; review?: boolean }): void {
    const key = subjectKey(what);
    const existing = held.get(key);
    const answering = existing?.answering === true || options?.answering === true;
    const review = options?.review === true;
    held.set(key, { subject: what, answering, review, ask: 'resubscribe' });
    if (isOpen()) askFor(what, answering, review, 'resubscribe', true);
  }

  /** The held declaration only: nothing on the wire, no store, no reader. */
  function declare(what: Subject, options: { review: boolean }): void {
    const existing = held.get(subjectKey(what));
    if (existing !== undefined) existing.review = options.review;
  }

  /** `true` when the pair went, which is what a bound re-arms on. */
  function refresh(what: Subject, options?: { review?: boolean; ask?: Ask }): boolean {
    // Nothing to ask when the socket is down: the reconnect re-subscribes
    // everything held, and that answer is fresher than this ask would be.
    if (!isOpen()) return false;
    sendNow({ kind: 'unsubscribe', what });
    // **Net zero on the wire's count**: the unsubscribe above gives one
    // entry back and the ask below takes one again, so a refresh must
    // decrement here or every refresh would leave this side counting one
    // more subscription than the server holds - and `release` would then
    // send frames for entries that do not exist.
    const key = subjectKey(what);
    const open = subscribed.get(key) ?? 0;
    if (open > 0) {
      if (open === 1) subscribed.delete(key);
      else subscribed.set(key, open - 1);
    }
    const declaration = held.get(key);
    // **A re-ask that states no scope keeps the held one.** The bound's
    // retry for a store still loading says nothing, and turning it into an
    // ordinary record would undo the review read it is retrying.
    const review = options?.review ?? declaration?.review ?? false;
    const ask = options?.ask ?? 'refresh';
    if (declaration !== undefined) {
      declaration.review = review;
      declaration.ask = ask;
    }
    askFor(what, declaration?.answering ?? false, review, ask, true);
    return true;
  }

  /**
   * A reply channel for one message, with the bound its caller is given.
   *
   * Registered before the message goes, because a refusal can come back as
   * fast as the send returns. A reply that never comes has no frame to resolve
   * it - an older server answers an unknown message with an `error` naming no
   * reply id - so the caller's only other way out is the timer.
   */
  function asked(
    bound: number | null,
    what: string,
  ): { replyTo: number; answer: Promise<unknown> } {
    const replyTo = nextReplyId;
    nextReplyId += 1;
    const answer = new Promise<unknown>((resolve, reject) => {
      const entry: PendingReply = { resolve, reject };
      if (bound !== null) {
        entry.timer = setTimeout(() => {
          if (!pending.delete(replyTo)) return;
          reject(new Error(`the server did not answer the ${what}`));
        }, bound);
      }
      pending.set(replyTo, entry);
    });
    return { replyTo, answer };
  }

  /** One message on its way with no reply: `false` when nothing went. */
  function sendClient(message: ClientMessage): boolean {
    if (!isOpen()) return false;
    sendNow(message);
    return true;
  }

  function dispatch(command: Command, at?: SessionSlot): Promise<unknown> {
    // Before anything is registered, so a command that never went leaves no
    // promise behind for a later failure to reject.
    if (!isOpen()) {
      // The throw is what callers catch and report; this is what the reader
      // sees: the loss noted for the seat the click was made in (#1638). The
      // seat is the caller's to state - a command's own payload names its
      // TARGET, which is another seat for a rail's close - and a dispatch the
      // caller gives no seat for (a command no column sent) notes nothing.
      if (at !== undefined) {
        refused(at);
        if (connection !== null) {
          journalRefusal(connection, subjectKey({ session: at }), NOT_SENT);
        }
      }
      throw new Error('the socket is not open');
    }

    const variant = variantOf(command);
    if (!ANSWERS_THROUGH_A_REPLY.has(variant)) {
      // **The write is synchronous here**, so by the time this line is
      // reached the frame has crossed or `sendNow` has thrown: there is no
      // window after it in which the answer could turn out wrong.
      sendNow({ kind: 'command', command, reply_to: null });
      return Promise.resolve(null);
    }

    const bound = replyBoundFor(variant, replyBoundMs);
    const { replyTo, answer } = asked(bound, 'command');
    try {
      sendNow({ kind: 'command', command, reply_to: replyTo });
    } catch (why) {
      // `JSON.stringify` is the one thing between the registration and the
      // send that can throw - a BigInt in a command - and an entry left
      // behind would be rejected later as though the command had gone.
      const registered = pending.get(replyTo);
      if (registered?.timer !== undefined) clearTimeout(registered.timer);
      pending.delete(replyTo);
      throw why;
    }
    return answer;
  }

  const made: Connection & BrowserWire & TerminalWire = {
    subscribe,
    unsubscribe,
    holds,
    refresh,
    showing,
    claimVaultEnrolment,
    relist,
    declare,
    release,
    dispatch,
    browserView(seat, tab) {
      if (!isOpen()) return Promise.reject(new Error('the socket is not open'));
      const { replyTo, answer } = asked(ATTACH_BOUND_MS, 'browser attach');
      sendNow({ kind: 'browser_view', seat, tab, reply_to: replyTo });
      return answer.then(attachOf);
    },
    browserViewPage(seat, target) {
      if (!isOpen()) return Promise.reject(new Error('the socket is not open'));
      const { replyTo, answer } = asked(ATTACH_BOUND_MS, 'browser attach');
      sendNow({ kind: 'browser_view_page', seat, target, reply_to: replyTo });
      return answer.then(attachOf);
    },
    browserTabs(seat) {
      if (!isOpen()) return Promise.reject(new Error('the socket is not open'));
      const { replyTo, answer } = asked(replyBoundMs, 'tab list');
      sendNow({ kind: 'browser_tabs', seat, reply_to: replyTo });
      return answer.then((body) => {
        if (typeof body !== 'object' || body === null) {
          throw new Error('the tab list answered nothing this page can read');
        }
        const held = body as Record<string, unknown>;
        if (held['ok'] !== true) {
          throw new Error(
            typeof held['why'] === 'string' && held['why'] !== ''
              ? held['why']
              : 'the browser could not list its tabs',
          );
        }
        return held['tabs'];
      });
    },
    browserDetach: () => sendClient({ kind: 'browser_detach' }),
    browserControl: (take) => sendClient({ kind: 'browser_control', take }),
    browserNav: (back) => sendClient({ kind: 'browser_nav', back }),
    browserResize: (width, height, scale) =>
      sendClient({ kind: 'browser_resize', width, height, scale }),
    terminalView(seat, id, cols, rows) {
      if (!isOpen()) return Promise.reject(new Error('the socket is not open'));
      const { replyTo, answer } = asked(ATTACH_BOUND_MS, 'terminal attach');
      sendNow({ kind: 'terminal_view', seat, id, cols, rows, reply_to: replyTo });
      return answer.then((body) => {
        if (typeof body !== 'object' || body === null) {
          throw new Error('the terminal attach answered nothing this page can read');
        }
        const held = body as Record<string, unknown>;
        if (held['ok'] !== true) {
          throw new Error(
            typeof held['why'] === 'string' && held['why'] !== ''
              ? held['why']
              : 'the terminal could not be opened',
          );
        }
        if (typeof held['id'] !== 'number') {
          throw new Error('the attach named no terminal');
        }
        return held['id'];
      });
    },
    terminalDetach: () => sendClient({ kind: 'terminal_detach' }),
    terminalResize: (seat, id, cols, rows) =>
      sendClient({ kind: 'terminal_resize', seat, id, cols, rows }),
    terminalPause: (paused) => sendClient({ kind: 'terminal_pause', paused }),
    terminalControl: (seat, id, take) => sendClient({ kind: 'terminal_control', seat, id, take }),
    terminalInput(id, bytes) {
      if (!isOpen()) return false;
      try {
        socket?.send(terminalInputFrame(id, bytes) as Uint8Array<ArrayBuffer>);
      } catch (why) {
        report('a terminal input frame could not be sent', why);
        return false;
      }
      return true;
    },
    onTerminalFrame(listener) {
      terminalListeners.add(listener);
      return () => {
        terminalListeners.delete(listener);
      };
    },
    clientPerf: (records) => sendClient({ kind: 'client_perf', records }),
    more(conversation, before = null, turns = MORE_TURNS) {
      if (!isOpen()) return false;
      sendNow({ kind: 'more', conversation, before, turns });
      return true;
    },
    commitDiff(session, sha) {
      if (!isOpen()) return false;
      sendNow({ kind: 'commit_diff', session, sha });
      return true;
    },
    fileContent(session, path, sha) {
      if (!isOpen()) return false;
      sendNow({ kind: 'file_content', session, path, sha });
      return true;
    },
    readDocument(session, path, reviewable) {
      if (!isOpen()) return false;
      sendNow({ kind: 'document_read', session, path, reviewable });
      return true;
    },
    seatRange(slot, epoch, from, to) {
      return sendRange(slot, epoch, from, to);
    },
    frame(bytes) {
      if (!isOpen()) return false;
      try {
        // `send` takes an ArrayBufferView over an ArrayBuffer; the encoder's
        // own view is one, and TS cannot see that through the default.
        socket?.send(bytes as Uint8Array<ArrayBuffer>);
      } catch (why) {
        report('a dictation frame could not be sent', why);
        return false;
      }
      return true;
    },
    sendChunk(bytes) {
      if (!isOpen() || socket === null) return Promise.resolve(false);
      const sock = socket;
      try {
        sock.send(bytes as Uint8Array<ArrayBuffer>);
      } catch (why) {
        report('a binary chunk could not be sent', why);
        return Promise.resolve(false);
      }
      if (sock.bufferedAmount <= SEND_CHUNK_HIGH_WATER) return Promise.resolve(true);
      if (drainSock !== sock) {
        // One drain loop per socket: a different socket's loop (a reconnect)
        // is ended first, and its waiters answer false.
        stopDrain(false);
        drainSock = sock;
        drainWaiters = [];
        drainTimer = setInterval(drainTick, SEND_CHUNK_POLL_MS);
      }
      return new Promise<boolean>((resolve, reject) => {
        drainWaiters.push({ resolve, reject, deadline: Date.now() + SEND_CHUNK_TIMEOUT_MS });
      });
    },
    watchCallOutput(session, callId, watch) {
      sendClient({ kind: 'call_output_watch', session, call_id: callId, watch });
    },
    browserInput(event) {
      if (!isOpen()) return false;
      inputSeq += 1;
      sendNow({ kind: 'browser_input', seq: inputSeq, event });
      return true;
    },
    browserFileAnswer(id, files) {
      return sendClient({ kind: 'browser_file_answer', id, files });
    },
    onBrowserFrame(fn) {
      frameListeners.add(fn);
      return () => frameListeners.delete(fn);
    },
    onMessage(fn) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    onAsk(fn) {
      askListeners.add(fn);
      return () => askListeners.delete(fn);
    },
    onStatus(fn) {
      statuses.add(fn);
      return () => statuses.delete(fn);
    },
    store(what) {
      return stores.get(what);
    },
    settings() {
      return settings;
    },
    settingsOwner,
    skew() {
      return protocolSkew;
    },
    serverProtocol() {
      return greetingProtocol;
    },
    status() {
      return status;
    },
    lastHeard() {
      return heardAt;
    },
    onHeard(fn) {
      heardListeners.add(fn);
      return () => heardListeners.delete(fn);
    },
    probe: probeNow,
    close() {
      move('closed');
      clearLiveness();
      currentDrop = null;
      // A closed connection has nothing to ask on: no pending ask mark can
      // receive its snapshot.
      gate?.asksLost();
      rangeAsks.clear();
      stopDrain(false);
      if (retry !== null) clearTimeout(retry);
      retry = null;
      failPending('the connection was closed');
      const current = socket;
      socket = null;
      current?.close();
    },
  };
  connection = made;
  // **The dictate subscription is taken at open, not at the first press.**
  // The server emits `dictate_started` the moment a take begins, so a
  // subscription racing that press would miss the frame and the take's row
  // would never draw. One subscription per connection is free, its answer is
  // an empty snapshot that settles the store at once, and `onopen` re-asks
  // every held subject - so a reconnect takes it again.
  subscribe('dictate');

  open();

  return made;
}
