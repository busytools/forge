/**
 * What a client and the server exchange, mirroring
 * `crates/forge-server/src/transport/envelope.rs`.
 *
 * **The envelope and the payload are tagged differently, and that is the
 * trap.** `ClientMessage` and `ServerMessage` are tagged on `kind`, which
 * sits beside a message's own fields. The `Command` and `SessionUpdate`
 * they carry are not: the core's own enums are externally tagged, so a
 * variant is its name around its own value rather than a `kind` field
 * among them. Writing a payload the envelope's way parses nowhere, and the
 * server refuses it as a message it does not know.
 *
 * `docs/book/src/socket.md` is the prose for this, and it is the page a
 * client author reads first.
 */

import type { ClientSettings, SessionSlot } from './wire/types';

/**
 * The protocol this client speaks.
 *
 * Fixed rather than negotiated: the server changes far more slowly than a
 * client's visuals do, and a difference is a fact the surface draws - the
 * rail footer carries both halves' build and socket numbers, and a mismatch
 * raises the notice beside it. Nothing refuses a connection over it.
 */
export const PROTOCOL_VERSION = 65;

/**
 * The server's bookkeeping error for a read cancelled by an unsubscribe,
 * matching `crates/forge-primitives/src/socket_frames.rs`'s own constant.
 *
 * A refresh or an unsubscribe releases the ask already outstanding, and the
 * server answers that superseded read with this sentence. It is bookkeeping
 * rather than a fault of the subject: never a refusal of the seat the read
 * was for, and the subject's own answer may still be on its way. The page's
 * socket and the ordering layers compare it: they treat it as bookkeeping
 * rather than a refusal.
 */
export const RELEASED_BEFORE_ANSWER = 'the seat was released before its read answered';

/**
 * The release this client was built from, baked in by the build.
 *
 * `client/src-tauri/Cargo.toml` is where `just release` sets it, and this
 * is the only way the built app can know it: a bundle carries no manifest to
 * read.
 */
export const CLIENT_VERSION = __FORGE_CLIENT_VERSION__;

/** A greeting whose protocol differs from this client's own. */
export interface Skew {
  /** The protocol the greeting declared. */
  serverProtocol: number;
  /**
   * The build the greeting named, or `null` when it named none.
   *
   * `null` is the case for a server that predates the greeting's own release
   * fields; a server ahead of this client carries them.
   */
  serverVersion: string | null;
}

/**
 * The release part of a build stamp, without the sha the build adds.
 *
 * Exported because the tests word the same sentences from it: a message
 * naming a release to install names the bare number, never the stamp.
 */
export function releaseOf(version: string): string {
  const [release] = version.split(/[+ ]/);
  return release ?? version;
}

/** The greeting's skew: the build it named, and the protocol it speaks. */
export function skewOf(greeting: Extract<ServerMessage, { kind: 'greeting' }>): Skew | null {
  if (greeting.version === PROTOCOL_VERSION) return null;
  return {
    serverProtocol: greeting.version,
    // Narrowed here rather than in the sentence, for the same reason
    // `settingsFrom` narrows beside it: the greeting crosses as blind JSON,
    // and a value that is not a string would reach the text as `v[object
    // Object]` at the one moment the text matters.
    serverVersion: releaseFrom(greeting.forge_version_short, greeting.forge_version),
  };
}

/** The first of the two stamps that is a release, or `null` when neither is. */
function releaseFrom(short: unknown, long: unknown): string | null {
  for (const stamp of [short, long]) {
    if (typeof stamp === 'string' && stamp !== '') return stamp;
  }
  return null;
}

/**
 * One sentence for a protocol skew: what the wire carries, and the way out.
 *
 * Both notice sites read from here, so the command and the halves that CAN be
 * named cannot be named at one site and forgotten at another.
 */
export function skewMessage(skew: Skew): string {
  const command = 'In the forge checkout run `just install` and restart forge.';
  const mine = `this client is v${CLIENT_VERSION} (protocol ${PROTOCOL_VERSION})`;
  // A server ahead of this client is the half this client cannot fix by
  // rebuilding the server: the half to update is this one, and the command
  // is the one that installs a client.
  if (skew.serverProtocol > PROTOCOL_VERSION) {
    const named =
      skew.serverVersion === null || skew.serverVersion === '' ? null : skew.serverVersion;
    const theirs =
      named === null
        ? `this forge server speaks protocol ${skew.serverProtocol}`
        : `this forge server is v${named} (protocol ${skew.serverProtocol})`;
    const command =
      named === null
        ? 'in the forge checkout run `just client-release <version>` with the release the server ' +
          'reports, and restart the app.'
        : `in the forge checkout run \`just client-release ${releaseOf(named)}\` and restart the app.`;
    return `${theirs}; ${mine}. This client is the half that is behind: ${command}`;
  }
  if (skew.serverVersion === null || skew.serverVersion === '') {
    return `this forge server speaks protocol ${skew.serverProtocol}; ${mine}. ${command}`;
  }
  if (releaseOf(skew.serverVersion) === releaseOf(CLIENT_VERSION)) {
    const release = releaseOf(CLIENT_VERSION);
    // "Reinstall both" is two commands, and this is the one branch where the
    // release to hand the client's installer is known: both halves are it.
    return (
      `this forge server and this client are both v${release}, but they speak protocols ` +
      `${skew.serverProtocol} and ${PROTOCOL_VERSION}: a mixed install of one build. Reinstall ` +
      `both: in the forge checkout run \`just install\` and \`just client-release ${release}\`, ` +
      'then restart.'
    );
  }
  return `this forge server is v${skew.serverVersion} (protocol ${skew.serverProtocol}); ${mine}. ${command}`;
}

/**
 * What a client can watch, and the address a subscription is held under.
 *
 * `board` is ONE project's read: its rows, schedules and connector sets, and
 * nothing of any other project (#2517, scoped per project by #3384).
 * `dictate_models` carries the models in use and the speaking status; the
 * models page and the dictation panel both draw it.
 *
 * `dictate` is the connection's own rather than a seat's: one subscription per
 * client, taken when it opens, carrying the take frames of that connection and
 * no other's. It has no read state - the server answers it with a `null`
 * snapshot - so nothing draws it and nothing re-reads it.
 */
export type Subject =
  | 'home'
  /** One project's board, named as `forge.toml` names the project. */
  | { board: { org: string; name: string } }
  /** The board's closed view: terminal live rows then the archive. */
  | 'archived'
  | { session: SessionSlot }
  | 'dictate_models'
  | 'dictate';

/**
 * A subscription's address as one string, which is what a store is keyed by.
 *
 * A subject is an object for a seat or a project's board and a string for the
 * rest, so a map keyed on the subject itself would never match two equal
 * values. The string subjects ARE their own key, which is the name the server
 * serialised.
 *
 * The parts are joined with a NUL rather than a slash, which an org, project,
 * label or name may contain: two subjects whose parts were shaped so the
 * joined strings matched would share one store, and each would draw the
 * other's snapshot.
 */
export function subjectKey(subject: Subject): string {
  if (typeof subject === 'string') return subject;
  if ('session' in subject) {
    const { org, project, label } = subject.session;
    return `session:${org}\u0000${project}\u0000${label}`;
  }
  const { org, name } = subject.board;
  return `board:${org}\u0000${name}`;
}

/**
 * The seat a subject names, or `null` for a named record or a project's
 * board: the object arm is not always a seat, so its `session` is read
 * through here rather than assumed.
 */
export function seatOfSubject(subject: Subject): SessionSlot | null {
  return typeof subject === 'object' && 'session' in subject ? subject.session : null;
}

/** The subjects whose key is the subject itself, which is what the wire sends. */
const NAMED_SUBJECTS: readonly string[] = ['home', 'archived', 'dictate_models', 'dictate'];

/**
 * The subject a store key names, or `null` for a key this client does not
 * know. The inverse of [`subjectKey`], used where the wire names no subject
 * and the side that attributed a refusal has to say which one it was.
 */
export function subjectFromKey(key: string): Subject | null {
  if (NAMED_SUBJECTS.includes(key)) return key as Subject;
  if (key.startsWith('board:')) {
    const [org, name] = key.slice('board:'.length).split('\u0000');
    if (org === undefined || name === undefined) return null;
    return { board: { org, name } };
  }
  const seat = key.startsWith('session:') ? key.slice('session:'.length) : null;
  if (seat === null) return null;
  const [org, project, label] = seat.split('\u0000');
  if (org === undefined || project === undefined || label === undefined) return null;
  return { session: { org, project, label } };
}

/**
 * A core command: the variant's name around its own fields.
 *
 * A struct variant crosses as its name around a field bag - `{cancel:
 * {key}}` - and the core's one unit variant a page sends, `vault_lock`,
 * as its name alone, which is the shape serde writes for a unit variant.
 *
 * Left unenumerated rather than written out here: every surface dispatches a
 * handful of the variants, and a union naming them would be a second copy of
 * an enum the server generates from. A caller builds the shape it means, and
 * the page that owns it is where that shape is stated.
 */
export type Command = string | Record<string, Record<string, unknown>>;

/**
 * One `SessionUpdate`, for a subscription that covers it.
 *
 * Three shapes, one per kind of variant the enum carries: a unit variant is
 * its name alone, a struct variant is its name around a field bag, and the one
 * newtype variant is its name around the value inside it.
 *
 * Open for the same reason as `Command`, and one more: every variant crosses
 * here, and the page that draws a subject is the only place that knows which
 * of them it acts on.
 */
export type SessionUpdate = string | { [variant: string]: unknown };

/** One frame of a repaired stretch: the number the seat minted for it, and the update itself. */
export interface SeatFrame {
  seq: number;
  update: SessionUpdate;
}

/**
 * Why the server pushed a whole record on a live subscription.
 *
 * **A push is not an answer.** A subscribe answer carries `ask`; a pushed
 * record carries `push` and no `ask`, and a pushed record is adopted as the
 * server's current full record for the subscription.
 */
export type SnapshotPush = 'session' | 'replacement';

/** Whether a snapshot's push marker is one of the two sources this client knows. */
export function isSnapshotPush(value: unknown): value is SnapshotPush {
  return value === 'session' || value === 'replacement';
}

/**
 * One subscribe or seat_range ask's lifecycle, reported by a transport to the
 * ordering layers: `sent` when its wire frame is written, `lost` when the ask
 * is cancelled or superseded before it is answered.
 */
export interface AskEvent {
  seat: SessionSlot;
  ask: number;
  /** 'subscribe' asks get marks; 'range' asks get range-ask entries. */
  kind: 'subscribe' | 'range';
  state: 'sent' | 'lost';
}

/**
 * The seat an update is addressed to, or `null` for one addressed to no seat.
 *
 * This is the core's own `SessionUpdate::slot`, which is `Some(key)` for the
 * variants that carry a `key: SessionSlot` and `None` for everything else - so
 * reading `key` IS reading that method, and the field is never anything but a
 * slot.
 *
 * It is what a client routes by: a subscription is a seat, and an update's
 * seat is the seat it belongs to.
 */
export function slotOf(update: SessionUpdate): SessionSlot | null {
  if (typeof update === 'string') return null;
  return slotOfPayload(Object.values(update)[0]);
}

/**
 * The `key` one update's payload carries, narrowed at the wire boundary.
 *
 * The reducer is handed the payload rather than the whole update (see
 * `apply.ts`), and a frame it records has to name its seat, so the narrowing
 * lives here with `slotOf`'s rather than as a second copy.
 */
export function slotOfPayload(payload: unknown): SessionSlot | null {
  const key: unknown = (payload as { key?: unknown } | null)?.key;
  return isSlot(key) ? key : null;
}

function isSlot(value: unknown): value is SessionSlot {
  if (value === null || typeof value !== 'object') return false;
  const fields = value as Record<string, unknown>;
  return (
    typeof fields['org'] === 'string' &&
    typeof fields['project'] === 'string' &&
    typeof fields['label'] === 'string'
  );
}

/**
 * What a document is, as the read detected it.
 *
 * `other` is kept as itself rather than bucketed - the lowercased bare
 * extension, or empty when the name carries none - so a viewer draws the
 * kind it was handed instead of one label for everything unknown.
 */
export type DocumentKind = 'markdown' | 'pdf' | 'text' | 'html' | 'svg' | { other: string };

/** One file the server's browser asked the person for (base64 on the wire). */
export interface BrowserFileWire {
  name: string;
  data: string;
}

/** One finished browser download as the server offers it. */
export interface BrowserDownloadWire {
  tab: number | null;
  name: string;
  data: string | null;
  error: string | null;
  dropped: boolean;
  lost: number | null;
}

/** One tab as a client's browser strip draws it. */
export interface BrowserTabRow {
  /** The host's tab number, which frames and input speak. */
  number: number;
  title: string;
  url: string;
  /** The session the row belongs to: the one whose calls drive it, or - for
   *  a person window - the one whose page opened it. */
  owner: SessionSlot;
  /** **A person's window**: a popup or new top-level target the host opened.
   *  The tab tools never name or drive it; the person views and drives it,
   *  and it is never an agent tab. */
  person: boolean;
  /** The tab whose page opened this one, when this is a popup: the surface
   *  follows a popup in and hands back to the tab that opened it. */
  opener: number | null;
  /** The server's own word, kept whole: a state this page has not seen is
   *  drawn as itself rather than as a neighbour it does not mean. */
  state: string;
  /** The page dialog holding this tab, when one is open. */
  dialog: { kind: string; message: string } | null;
}

/** One profile's tabs and how the profile itself is doing. */
export interface BrowserTabList {
  profile: string;
  /** The id the binary frames carry for the profile. */
  id: number;
  /** Whether its browser host is up. */
  up: boolean;
  /** Whether a driver is attached and running. */
  connected: boolean;
  /** When the idle clock closes it, as Unix epoch milliseconds. */
  closing_at_ms: number | null;
  rows: BrowserTabRow[];
}

/** What a client sends. */
export type ClientMessage =
  /**
   * A liveness probe, sent after a quiet spell and on a return from the
   * background.
   *
   * Application-level rather than a WebSocket control frame because a page
   * cannot send one, so this is the one mechanism the page's socket uses. Any
   * inbound frame answers it; the reply proves the link carries frames in
   * both directions.
   */
  | { kind: 'ping' }
  | {
      kind: 'subscribe';
      what: Subject;
      /**
       * Whether this client can answer the prompts it is shown.
       *
       * Off unless the client says otherwise. Every prompt reaches every
       * subscriber and a permission, question or tool ask parks for the
       * person whoever is attached, so declaring nothing only means this
       * client is not handed the browser or terminal hand-offs that need a
       * view to draw them. It is declared on the FIRST subscribe and stands
       * for the connection.
       */
      answering: boolean;
      /**
       * The review page's own read: the server answers the base it last
       * checked and refreshes it off the read, waiting only on a seat that
       * has no session to deliver the check. Every other read serves the
       * stores and never checks the base.
       */
      review: boolean;
      /**
       * Client-minted ask id: unique among the asks the client mints and
       * strictly increasing. A fresh connection starts at 1 and keeps one
       * counter across its automatic redials. The server treats the id
       * opaquely and echoes it.
       */
      ask: number;
    }
  | { kind: 'unsubscribe'; what: Subject }
  /**
   * Which seat this connection has on screen, `null` when it shows none.
   *
   * A state assertion, not an event: the last one wins and repeating it is a
   * no-op. A showing spends a seat's diamond, its failure mark and its death
   * trace once the seat is also subscribed, so a client that keeps every
   * visited seat subscribed spends nothing until the reader opens one.
   */
  | { kind: 'showing'; seat: SessionSlot | null }
  /**
   * **This connection holds an enrolment's sealed blob.** The core checks the
   * device id and purpose against its store before trusting it; an accepted
   * claim is what makes a rotated refresh token reach this connection and no
   * other, and the answer carries the token the session holds now.
   */
  | { kind: 'vault_enrolment_claim'; enrolment: string; purpose: string }
  | { kind: 'command'; command: Command; reply_to: number | null }
  | { kind: 'more'; conversation: SessionSlot; before: string | null; turns: number }
  /**
   * Ask for the frames a seat's stream emitted between two numbers.
   *
   * **Every numbered frame the workspace emits for a seat is numbered on that
   * seat's own counter** (the `Dictate*` take family and `VoiceAudio` cross
   * unsequenced), so a client that reads 5 and then 7 knows exactly one frame
   * went missing. `epoch` is the occupant those numbers belong to: a seat
   * whose occupant has changed has started counting again at 1, and a repair
   * across the two is refused rather than answered - so an `error` naming
   * `seat_range` means read the seat again.
   */
  | {
      kind: 'seat_range';
      slot: SessionSlot;
      epoch: string | null;
      from: number;
      to: number;
      /**
       * Client-minted ask id, from the same counter as `subscribe`'s:
       * unique among the asks the client mints and strictly increasing.
       */
      ask: number;
    }
  /**
   * One commit's own diff, for a review page's commit scopes.
   *
   * On demand rather than carried on the record: a branch can hold dozens of
   * commits, and every reader of a record would pay their content on every
   * read for a scope only one page draws. The answer is a `commit_diff`
   * message or an `error` naming it.
   */
  | { kind: 'commit_diff'; session: SessionSlot; sha: string }
  /**
   * Ask for one file's whole content at a revision, for the review page's
   * between-hunk expansion.
   *
   * The record's diff carries bounded hunks, so the lines between them are
   * exactly what it does not carry. `sha` names the scope's own revision
   * and `null` is the seat's branch tip, the new side of the all-changes
   * diff. The answer is a `file_content` message; a read that could not run
   * answers as itself rather than as an error.
   */
  | { kind: 'file_content'; session: SessionSlot; path: string; sha: string | null }
  /**
   * Ask for one document out of a seat's own tree, for a viewer's route.
   *
   * `path` resolves against the seat's working directory, and `reviewable`
   * is what a hand-off flagged: it rides the read back so the route knows
   * whether to offer comments. The answer is a `document_read` message or
   * an `error` naming it, and those are its only two.
   */
  | { kind: 'document_read'; session: SessionSlot; path: string; reviewable: boolean }
  /**
   * Attach this connection to one of a seat's browser tabs, as a viewer.
   *
   * `tab` is the tab to drive; `null` is the asking seat's current tab, else
   * its profile's first. Attaching again replaces what this connection was
   * viewing. The answer is a `browser_view` naming the profile's wire id and
   * the tab, then a `browser_nav_state`, then frames.
   */
  | {
      kind: 'browser_view';
      seat: SessionSlot;
      tab: number | null;
      /** Answers the attach when the sender waits; the page connection's does. */
      reply_to?: number | null;
    }
  /**
   * Open the page a parked hand-off named, addressed by its CDP target.
   *
   * **A tab number is not an identity across a host restart**: the successor
   * host's first tab takes number 1 again, so a hand-off that outlived the
   * replacement is opened by page and refused by name when the page is gone.
   */
  | {
      kind: 'browser_view_page';
      seat: SessionSlot;
      target: string;
      /** Answers the attach, as `browser_view`'s does. */
      reply_to?: number | null;
    }
  /**
   * The tabs of this seat's profile, for a client's strip.
   *
   * Answered through `reply_to` with `{ok: true, tabs}`, where `tabs` is a
   * [`BrowserTabList`]; the connection then follows every change as a pushed
   * `browser_tabs`.
   */
  | { kind: 'browser_tabs'; seat: SessionSlot; reply_to?: number | null }
  /** Stop viewing the attached profile: the takeover lowered. */
  | { kind: 'browser_detach' }
  /**
   * One input event from the controlling viewer. **The wire carries the
   * gesture, not CDP**: the server maps it to the engine's own input.
   */
  | { kind: 'browser_input'; seq: number; event: BrowserInputEvent }
  /** Take the controller role for the viewed surface, or give it back. */
  | { kind: 'browser_control'; take: boolean }
  /** Move the viewed page through its own history: the bar's arrows. */
  | { kind: 'browser_nav'; back: boolean }
  /**
   * The controller's surface changed size: the page is laid out to it.
   *
   * `width` and `height` are the surface's DEVICE pixels - the client
   * multiplies its CSS box by the ratio it draws at - and `scale` is that
   * ratio, which the host gives the engine.
   */
  | { kind: 'browser_resize'; width: number; height: number; scale: number }
  /** The files a person chose for a page's dialog, or none for a dismiss. */
  | { kind: 'browser_file_answer'; id: number; files: BrowserFileWire[] }
  /**
   * Attach this connection to one of a seat's terminals, as a viewer. The
   * answer is a `terminal_view` carrying the screen as a VT stream, then
   * output frames as the shell writes them.
   */
  | {
      kind: 'terminal_view';
      seat: SessionSlot;
      /**
       * The terminal to attach to, or null to open the seat's terminal - the
       * person's door on a seat no agent has touched.
       */
      id: number | null;
      /**
       * The grid the client will draw on, so the repaint is laid out for it.
       * Null for an attach with no surface behind it.
       */
      cols: number | null;
      rows: number | null;
      /** Answers the attach when the sender waits; the surface's open does. */
      reply_to?: number | null;
    }
  /** Stop viewing the attached terminal: the surface lowered. */
  | { kind: 'terminal_detach' }
  /**
   * The attached surface changed size, in columns and rows. The PTY and the
   * model resize.
   */
  | { kind: 'terminal_resize'; seat: SessionSlot; id: number; cols: number; rows: number }
  /**
   * Client-driven flow control. A resume is answered with a fresh
   * `terminal_view`; the frames a pause dropped are not replayed.
   */
  | { kind: 'terminal_pause'; paused: boolean }
  /**
   * Take the person's control of the attached terminal, or give it back. One
   * controller at a time, like the browser's role: a take always lands, and
   * the previous holder hears it lost the role.
   */
  | { kind: 'terminal_control'; seat: SessionSlot; id: number; take: boolean }
  /**
   * One page's own perf records, for a client with no shell to write them.
   *
   * **The records stay as the page serialised them**: the server's part is
   * the file, written beside `forge.log`, and nothing answers the batch.
   */
  | { kind: 'client_perf'; records: unknown[] }
  /**
   * Start or stop tailing one call's output on this connection.
   *
   * A state assertion, not a request: set semantics per `(connection,
   * session, call_id)`. Nothing answers it.
   */
  | { kind: 'call_output_watch'; session: SessionSlot; call_id: string; watch: boolean }
  /**
   * Ask for one dispatch's own transcript, newest page or the page above a
   * cursor, for an agent row that is open.
   *
   * `before` is the cursor a page answered with (`u:<uuid>`), or `null` for
   * the newest page. `turns` is clamped to `1..=SUBSCRIBE_TURNS` like a `more`
   * ask; it sizes the sidecar row read (`turns * 150` rows), and both the store
   * and the sidecar pages are cut under `[server] more_page_cap_kb`.
   */
  | {
      kind: 'dispatch';
      conversation: SessionSlot;
      dispatch: string;
      before: string | null;
      turns: number;
    }
  /**
   * Start or stop tailing one dispatch's new frames on this connection.
   *
   * A state assertion, not a request: set semantics per `(connection, seat,
   * dispatch)`. Nothing answers it; new frames arrive as `dispatch_frame`.
   */
  | { kind: 'watch_dispatch'; conversation: SessionSlot; dispatch: string; watch: boolean };

/**
 * What a `dispatch_page` read found: the frames it carries, no frames at all,
 * or a dispatch that could not be read.
 *
 * `empty` means the answer carries no frames: a dispatch the server knows with
 * none yet (a sidecar meta exists for it with no frames; a store entry with no
 * frames is treated as absent and falls through), or an older-page ask that
 * reached the start of what the store or sidecar kept. On an earlier `empty`
 * answer the client keeps its drawn timeline and drops its Load earlier
 * control.
 */
export type DispatchPageState = 'frames' | 'empty' | 'unavailable';

/** What the server sends. */
export type ServerMessage =
  /** The answer to a `ping`, and proof the peer is reading. */
  | { kind: 'pong' }
  | {
      kind: 'greeting';
      version: number;
      /**
       * The build the server is, in the greeting because that is the only
       * channel both halves have before anything else crosses. Absent from
       * a server that predates the fields.
       */
      forge_version?: string;
      forge_version_short?: string;
      settings: ClientSettings;
    }
  /**
   * The effective config, pushed once after the greeting and again on every
   * applied reload. Server-wide rather than seat-scoped: every connection
   * holds the same document, and it is narrowed in `wire/settings.ts`.
   */
  | { kind: 'settings'; document: unknown }
  /**
   * A subject's whole read: its answer to a subscribe, and the only whole
   * record a subscription is sent.
   *
   * `version` is the number the record is at. The store keeps it, applies
   * only a patch numbered `version + 1`, and treats anything else as a gap -
   * one more whole read, never a loop.
   *
   * **Exactly one of `ask` and `push` is present.** `ask` is the wire ask id
   * the subscribe carried, echoed so the page matches the answer to the ask
   * it minted by id rather than by position. `push` names why the server
   * pushed a whole record on a live subscription; a push answers no ask and
   * is adopted as the server's current full record.
   */
  | {
      kind: 'snapshot';
      subject: Subject;
      version?: number;
      ask?: number;
      push?: SnapshotPush;
      data: unknown;
    }
  /**
   * One subject's change: only the fields that moved.
   *
   * Absent means unchanged; a present `null` clears an optional value; a list
   * field crosses as `set`/`removed` entries addressed by id. `version` is
   * absent on a seat's patch - a seat's stream is numbered by its own frames
   * (`update.seq`), and its patch is a whole-field replacement applied as it
   * arrives.
   */
  | { kind: 'patch'; subject: Subject; version?: number; data: unknown }
  /**
   * One frame of a seat's stream.
   *
   * `seq` is the number its OLDEST update was minted under, and `span` how
   * many of the seat's numbers the frame stands for: a run of token appends
   * crosses as the single frame they draw as, and counting only its oldest
   * would leave the client asking for numbers it had already drawn. `seq` is
   * absent or null for an unsequenced frame - the `Dictate*` take family,
   * `VoiceAudio` - and for a frame belonging to no seat, and `span` is 0 only
   * on the turn the batch forges from a delivery - a frame with no number -
   * and 1 everywhere else, the out-of-band `read_call_output` answer
   * included. Both are absent from a server older than the fields.
   */
  | { kind: 'update'; update: SessionUpdate; seq?: number | null; span?: number }
  /**
   * A repaired stretch, in answer to `seat_range`: the frames numbered in
   * `from..=to`, oldest first, each carrying the number it was minted under
   * and the update in the same shape a live `update` carries. `ask` is the
   * range ask's id, echoed so the page matches the answer to its ask.
   */
  | {
      kind: 'seat_frames';
      slot: SessionSlot;
      epoch: string | null;
      frames: SeatFrame[];
      ask: number;
    }
  /**
   * A page of one conversation, in answer to `more`, with the cursor for the
   * next.
   *
   * Each turn carries its own key and its own MESSAGES - the CLI's frames, the
   * same shape the session snapshot's `conversation` carries. How a run of
   * tool calls groups inside a turn is a drawing decision, so it is the
   * client's; what the server keeps is the boundary between turns, because
   * the paging contract is built on it and a page that split one would leave
   * a client stitching half a turn to the other half.
   */
  | { kind: 'page'; conversation: SessionSlot; turns: unknown[]; cursor: string | null }
  /**
   * A page of one dispatch's transcript, in answer to `dispatch`.
   *
   * `messages` carry the dispatch's own frames first - the `Task`/`Agent` call
   * frame plus the own task lifecycle frames the store kept (`task_started`,
   * `task_progress` coalesced to the newest or dropped, `task_notification`; a
   * sidecar page prepends the call frame alone) - then the page slice of its
   * parented frames, oldest first within the page. The own frames count
   * against the page budget (`more_page_cap_kb`) and sit outside the cursor
   * and cut arithmetic. `cursor` is the `u:<uuid>` ask for the page above when
   * the server holds older frames, else `null`. `state` says what the read
   * found: `frames` when messages are carried, `empty` when the answer carries
   * no frames (a dispatch the server knows with none yet (a sidecar meta exists
   * for it with no frames; a store entry with no frames is treated as absent
   * and falls through), or an older-page ask that reached the start of what
   * the store or sidecar kept), `unavailable` when the dispatch could not be
   * read.
   */
  | {
      kind: 'dispatch_page';
      conversation: SessionSlot;
      dispatch: string;
      messages: unknown[];
      cursor: string | null;
      state: DispatchPageState;
    }
  /**
   * One new frame of an open, watched dispatch, pushed while its row is open.
   *
   * `msg` is one of the CLI's frames, the same shape a turn's `messages` hold:
   * the dispatch's parented frames and its own task lifecycle frames minted
   * live (never the call frame).
   */
  | { kind: 'dispatch_frame'; conversation: SessionSlot; dispatch: string; msg: unknown }
  /**
   * The turns a turn end settled, in the server's own fold: the delta that
   * replaced the newest-page `more` a `turn_complete` or `turn_cancelled`
   * update used to make (rule 32).
   *
   * `seq` is the seat's turn-end update seq this same frame follows, which is
   * what lets the stream gate hold it behind the updates it depends on.
   * `reread` says the server could not build the turn end's settled rows (the
   * turns are then empty) and the client answers with exactly one newest-page
   * `more` (rule 32's data-loss clause).
   */
  | {
      kind: 'settled_turns';
      slot: SessionSlot;
      turns: unknown[];
      seq: number;
      reread: boolean;
    }
  /**
   * The answer to `commit_diff`: one commit's own bounded diff, in the same
   * layer shape the record's content read carries, so both scopes draw
   * through one parse.
   */
  | { kind: 'commit_diff'; sha: string; files: unknown; truncated: boolean }
  /**
   * The answer to `file_content`: the file's lines at the revision asked
   * for, or why the read could not run.
   *
   * `session`, `path` and `sha` are named back so a page holding two
   * seats, two scopes or several files routes each answer to its own ask;
   * the content itself is narrowed where it enters, in `session/wire.ts`.
   */
  | {
      kind: 'file_content';
      session: SessionSlot;
      path: string;
      sha: string | null;
      content: unknown;
    }
  /**
   * One document, as the read answered: the seat it was read for, the
   * resolved absolute path, the detected kind, the bytes base64, the flag
   * the hand-off passed, the document's own hash, and the review it already
   * carries.
   *
   * `session` is named back so a page holding two seats routes each answer
   * to its own viewer - the same reason a refusal names its seat. `bytes`
   * is base64 because the wire is JSON, and `document_kind` because the
   * envelope is already tagged on `kind`. `content_hash` crosses as
   * decimal digits - JS numbers are exact only to 2^53 - and `threads` /
   * `reviews` are the document scope's own store read.
   */
  | {
      kind: 'document_read';
      session: SessionSlot;
      path: string;
      document_kind: DocumentKind;
      bytes: string;
      reviewable: boolean;
      content_hash: string;
      threads: unknown[];
      reviews: unknown[];
    }
  /** The answer to a command that asked for one, a refusal included. */
  | { kind: 'reply'; reply_to: number; body: unknown }
  /**
   * `seat` names the conversation a refusal belongs to where it belongs to
   * one: a `more` the server could not answer names its seat, so a client
   * holding several seats' asks drains only its own. Absent from a server that
   * predates the field, and from refusals that are about nothing seat-shaped.
   *
   * `dispatch_id` is the dispatch a refused command answered by - a press
   * that named one hears its refusal by name. `null` when the refused
   * command named none, and absent from a server that predates the field.
   */
  | {
      kind: 'error';
      what: string;
      why: string;
      /**
       * The conversation the refusal belongs to, or `null` where it belongs
       * to none. **The wire sends `null`, not an absent field**, so a reader
       * tests it as a value rather than for presence (#2420).
       *
       * The conversation fold is the one reader that ACTS on null: a
       * seatless `subscribe` refusal may belong to any seat. The other three
       * - `session/stream`, `session/live` and `doc/live` - read the field
       * only on `seat_range` and `document_read` refusals, which the server
       * always names by seat, so their null test is type-driven rather than a
       * case the wire produces.
       */
      seat?: SessionSlot | null;
      /**
       * The subscription a refusal belongs to, when THIS side synthesized the
       * frame.
       *
       * **The wire's own errors name no subject** - an `error` carries `what`
       * and `why`, and a subscribe refusal is attributed by the side that
       * remembers what it asked for. That side says which subject it was, so
       * a page does not act on another subject's refusal; absent means the
       * frame came off the wire and the reader falls back to its own store.
       */
      subject?: Subject;
      dispatch_id?: number | null;
      /**
       * The ask id a subscribe or `seat_range` error answers, or a
       * `client_message` decode-failure error echoing the raw frame's `ask`;
       * absent when the frame named none and on every other error.
       */
      ask?: number;
      /**
       * For a `seat_range` error: the epoch the refused ask named. The key is
       * omitted when the ask named none - the wire never sends `null` - and
       * absent on every other error.
       */
      epoch?: string;
    }
  /**
   * A profile's viewer state: which viewer controls it, and how many are
   * attached. `id` is the profile's wire id, the same one the binary frames
   * carry; `viewer` is this connection's own, which is what `controller`
   * names when this surface holds the role. **`editable` is the page's
   * focused node**, and its absence is a v32 server that never sends it.
   */
  | {
      kind: 'browser_view';
      id: number;
      profile: string;
      /** The tab this state is for; a frame for another tab is not this one's. */
      tab: number;
      controller: number | null;
      viewers: number;
      viewer: number;
      editable?: boolean;
    }
  /** Where the viewed tab's history sits: what the bar's arrows may do. */
  | {
      kind: 'browser_nav_state';
      id: number;
      tab: number;
      can_back: boolean;
      can_forward: boolean;
    }
  /** The viewed tab's browser stopped, and why. */
  | { kind: 'browser_surface_failed'; id: number; tab: number; reason: string }
  /**
   * The viewed profile's tabs, pushed once the connection asked with
   * `browser_tabs` and then once per change.
   */
  | ({ kind: 'browser_tabs' } & BrowserTabList)
  /**
   * A page asked for a file: the client opens its picker and answers
   * `browser_file_answer` under the same id.
   */
  | { kind: 'browser_file_dialog'; id: number; tab: number; multiple: boolean }
  /**
   * A page's download finished on the server: the client opens its save door
   * and writes the bytes, or says `error` and writes nothing. The wire omits
   * `tab` for a profile-level drop and `dropped`/`lost` when absent; the
   * client reads each as the `null`/`false` below.
   */
  | {
      kind: 'browser_download';
      tab: number | null;
      name: string;
      data: string | null;
      error: string | null;
      dropped: boolean;
      lost: number | null;
    }
  /**
   * One terminal's screen, as a VT stream a client can draw, and where the
   * byte stream continues from. `seq` is the last sequence the repaint
   * reflects, so a chunk at or below it is one the screen already carries.
   */
  | {
      kind: 'terminal_view';
      seat: SessionSlot;
      id: number;
      cols: number;
      rows: number;
      seq: number;
      screen: string;
      viewers: number;
      /** This connection's own viewer number, compared against the holder. */
      viewer: number;
      /** Who holds the person's control; null when the agent does. */
      controller: number | null;
    }
  /**
   * Who holds a terminal's input, pushed to every viewer of it on a take or
   * a release.
   */
  | {
      kind: 'terminal_control';
      seat: SessionSlot;
      id: number;
      controller: number | null;
    };

/** The modifier keys a person held for one input gesture. */
export interface InputModifiers {
  alt: boolean;
  control: boolean;
  meta: boolean;
  shift: boolean;
}

/**
 * One input event a controlling viewer sends, in CSS pixels for the page's
 * viewport.
 *
 * **A gesture, not CDP**: the server turns a press into the engine's own
 * input, and the method names stay there.
 */
export type BrowserInputEvent =
  | {
      kind: 'mouse';
      action: 'move' | 'press' | 'release';
      x: number;
      y: number;
      /** 0 left, 1 right, 2 middle. */
      button: number;
      clicks: number;
      modifiers: InputModifiers;
    }
  | {
      kind: 'wheel';
      x: number;
      y: number;
      delta_x: number;
      delta_y: number;
      modifiers: InputModifiers;
    }
  | {
      kind: 'key';
      down: boolean;
      key: string;
      code: string;
      windows_vk: number;
      modifiers: InputModifiers;
    }
  | { kind: 'text'; text: string };

/**
 * The largest page one `more` asks for, and the page the history walks use.
 *
 * A page carries whole turns, so the ask is a count rather than a position:
 * the boundary can never land inside a turn, and the server errs toward
 * repeating a row rather than toward a gap. The column sizes the reader's
 * own pull from what it has measured; this is that size's ceiling, and the
 * count the dispatch and compaction walks keep asking for.
 */
export const MORE_TURNS = 20;

/**
 * The newest turns a subscribe answers with, at most.
 *
 * The server's ceiling is `SUBSCRIBE_TURNS`
 * (`crates/forge-server/src/transport/wire.rs`), and its comment keeps that
 * equal to `MORE_TURNS`; `[server] first_frame_cap_kb` can carry fewer turns
 * than this. The seat record trims to it, so a long-lived seat holds no more
 * turns than a read can carry.
 */
export const SUBSCRIBE_TURNS = 20;
