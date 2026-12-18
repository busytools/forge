/**
 * The composer's test fixtures: the props a session page would build, and a
 * connection that records what it was sent.
 *
 * A plain module rather than a rune-bearing one, because the reactive half of
 * the harness is `Harness.svelte`: runes compile in `.svelte` and `.svelte.ts`
 * files, and a `.svelte.ts` module is TypeScript with runes in it, which the
 * TypeScript parser reads as a syntax error.
 *
 * Nothing the app ships imports this file.
 */

import type { ServerMessage, SessionUpdate } from '../protocol';
import type { Connection, ConnectionStatus } from '../socket';
import { Stores } from '../stores';
import { SubjectStreams } from '../wire/apply';
import { DEFAULT_SETTINGS, type ClientSettings, type SessionSlot } from '../wire/types';
import type { ComposerProps, ComposerRecord, SeatRead } from './view';

export const SLOT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };

/** A record with nothing in it, which is the seat the tests start from. */
export function record(over: Partial<ComposerRecord> = {}): ComposerRecord {
  return {
    slot: SLOT,
    composer: { take: null, notice: null, machine: null },
    pending_asks: [],
    header: { turn_in_flight: false },
    slash_commands: [],
    subagents: [],
    file_index: { entries: {} },
    resume_sessions: [],
    ...over,
  };
}

/** A seat that is running and taking input, which is the one that is not blocked. */
export function seatRead(over: Partial<SeatRead> = {}): SeatRead {
  return { lifecycle: 'Running', reason: null, waking: false, pendingDepth: 1, ...over };
}

/** The props a page hands the composer, which every test starts from. */
export function props(over: Partial<ComposerProps> = {}): ComposerProps {
  return {
    record: record(),
    slot: SLOT,
    seat: seatRead(),
    refused: null,
    connection: wire().connection,
    dictation: false,
    voice: false,
    reading: false,
    ...over,
  };
}

/**
 * A take in flight, as the WIRE carries one.
 *
 * Snake-case and a two-slot `progress`, because this goes into a record the
 * composer narrows: a fixture in the narrowed shape reads as a take with no
 * clock, no level and no readings, which is what the composer's own by-width
 * page showed before this was fixed.
 */
export function take(over: Record<string, unknown> = {}): Record<string, unknown> {
  return {
    phase: 'recording',
    levels: [0.2, 0.5, 1],
    peak_db: -18,
    progress: [0, null],
    floor_db: -50,
    elapsed_ms: 7000,
    ...over,
  };
}

/** A permission request for the dock, hand-written: the option ids are this test's, not the core's. */
export function permissionAsk(toolId = 'tu-1', over: Record<string, unknown> = {}): unknown {
  return {
    kind: 'permission',
    request: {
      tool_call: {
        tool_call_id: toolId,
        title: 'Bash',
        kind: 'execute',
        status: 'pending',
        content: [],
        locations: [],
        raw_input: { command: 'git push origin main' },
      },
      display: {
        title: 'Bash',
        display_name: null,
        description: 'Runs a command in your shell.',
        decision_reason: null,
      },
      options: [
        { option_id: 'opt-once', name: 'Allow once', kind: 'allow', action: { kind: 'allow' } },
        { option_id: 'opt-deny', name: 'Deny', kind: 'deny', action: { kind: 'deny' } },
        {
          option_id: 'opt-notes',
          name: 'Tell the agent something else',
          kind: 'notes',
          action: { kind: 'deny' },
        },
      ],
      ...over,
    },
  };
}

/**
 * A question for the dock, hand-written, with whatever the test overrides in
 * its prompt: the default option ids are this test's own.
 *
 * The index is a parameter because one tool call carries every question in a
 * batch: the core reuses the tool id and advances this, so a test that needs two
 * questions of one call needs two of these.
 */
export function questionAsk(
  toolId = 'tu-q',
  prompt: Record<string, unknown> = {},
  index = 0,
  total = 1,
): unknown {
  return {
    kind: 'question',
    request: {
      tool_call: {
        tool_call_id: toolId,
        title: 'AskUserQuestion',
        kind: 'other',
        status: 'pending',
        content: [],
        locations: [],
        raw_input: {},
      },
      prompt: {
        header: 'Environments',
        question: 'Pick the environments to deploy to.',
        multi_select: true,
        options: [
          {
            option_id: 'q-staging',
            label: 'Staging',
            description: 'The pre-production cluster',
            preview: 'deploy --env staging',
          },
          { option_id: 'q-prod', label: 'Production', description: null, preview: null },
        ],
        ...prompt,
      },
      question_index: index,
      total_questions: total,
    },
  };
}

/** A held Slack post as the core offers one, with whatever the test overrides. */
export function slackDraftAsk(over: Record<string, unknown> = {}): unknown {
  return {
    kind: 'slack_draft',
    request: {
      id: '0192e1c0-0000-7000-8000-000000000000',
      workspace: 'Acme',
      conversation: 'C0123456789',
      conversation_label: '#granite-staging-alerts',
      thread_ts: null,
      text: 'Deploy finished on staging.',
      operation: 'post',
      thread: null,
      tagged: [],
      ...over,
    },
  };
}

/** A held configuration write as the core offers one, with whatever the test overrides. */
export function settingsWriteAsk(over: Record<string, unknown> = {}): unknown {
  return {
    kind: 'settings_write',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000bb',
      edits: [
        {
          key: 'orgs.Default.projects.forge.max_threads',
          current: 2,
          proposed: 4,
          unset: false,
        },
      ],
      ...over,
    },
  };
}

/**
 * A held vault call as the core offers one, with whatever the test overrides.
 *
 * The request is the draft itself: the core sends it beside `kind`, and every
 * field on it is safe to draw - no secret value has a key here. A locked
 * fixture of an existing item carries the id-only summary and no item name,
 * matching the core's key-free draft, while a caller-supplied create or
 * folder-create name stays; the unlocked one keeps the named item.
 */
export function vaultAsk(over: Record<string, unknown> = {}): unknown {
  const locked = over['needs_unlock'] === true;
  return {
    kind: 'vault',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000cc',
      tool: 'vault__get',
      summary: locked ? 'read the password for item cipher-id' : "read the password for 'bank'",
      item_id: 'cipher-id',
      item_name: locked ? null : 'bank',
      field: 'password',
      masked_diff: null,
      attachment: null,
      needs_unlock: false,
      ...over,
    },
  };
}

/**
 * A held vault batch as the core offers one, with whatever the test overrides.
 *
 * The request is the batch draft itself: the core sends it beside `kind`, and
 * every field on it is safe to draw - no secret value has a key here. A locked
 * fixture carries id-only summaries and no item names for existing items,
 * matching the core's key-free draft; the caller-supplied folder-create name
 * is key-free too and stays. The unlocked one keeps the named items.
 */
export function vaultBatchAsk(over: Record<string, unknown> = {}): unknown {
  const locked = over['needs_unlock'] === true;
  return {
    kind: 'vault_batch',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000db',
      summary: '3 vault actions, applied in order',
      actions: locked
        ? [
            {
              tool: 'vault__update',
              summary: "change password, notes on 'cipher-bank'",
              item_id: 'cipher-bank',
              item_name: null,
              masked_diff: 'notes, password changed',
              attachment: null,
            },
            {
              tool: 'vault__trash',
              summary: "move 'cipher-forum' to the trash",
              item_id: 'cipher-forum',
              item_name: null,
            },
            {
              tool: 'vault__folder_create',
              summary: "create folder 'Finance'",
              item_id: null,
              item_name: 'Finance',
            },
          ]
        : [
            {
              tool: 'vault__update',
              summary: "change password, notes on 'bank'",
              item_id: 'cipher-bank',
              item_name: 'bank',
              masked_diff: 'notes, password changed',
              attachment: null,
            },
            {
              tool: 'vault__trash',
              summary: "move 'old forum' to the trash",
              item_id: 'cipher-forum',
              item_name: 'old forum',
            },
            {
              tool: 'vault__folder_create',
              summary: "create folder 'Finance'",
              item_id: 'cipher-folder',
              item_name: 'Finance',
            },
          ],
      needs_unlock: false,
      ...over,
    },
  };
}

/** A browser hand-off as the core offers one, with whatever the test overrides. */
export function browserHandOffAsk(over: Record<string, unknown> = {}): unknown {
  return {
    kind: 'browser_hand_off',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000aa',
      reason: 'The sign-in page is showing a CAPTCHA.',
      tab: 2,
      target: 'page-2',
      ...over,
    },
  };
}

/** A terminal hand-off as the core offers one, with whatever the test overrides. */
export function terminalHandOffAsk(over: Record<string, unknown> = {}): unknown {
  return {
    kind: 'terminal_hand_off',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000ee',
      reason: 'sudo needs the account password before the reinstall can run.',
      terminal: 1,
      ...over,
    },
  };
}

/** A document hand-off as the core offers one, with whatever the test overrides. */
export function documentHandOffAsk(over: Record<string, unknown> = {}): unknown {
  return {
    kind: 'document_hand_off',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000dd',
      path: '/proj/docs/plan.md',
      reviewable: true,
      ...over,
    },
  };
}

/** One command the composer sent, as the connection received it. */
export interface Sent {
  command: Record<string, Record<string, unknown>>;
}

/** One connection two composers can be mounted on, which is two clients on one seat. */
export interface Wire {
  sent: Sent[];
  /** Every binary frame a take sent, in the order the take sent it. */
  frames: Uint8Array[];
  /** Whether the socket takes frames: `false` holds them, as a socket that is down does. */
  takes: boolean;
  /** Whether the socket takes commands: `false` throws, as a closed socket does. */
  down: boolean;
  /**
   * Whether the socket died without this page hearing about it: `status()`
   * still answers open, and the shell refuses the write instead of the call
   * throwing here - the window a no-reply dispatch used to call success.
   */
  dead: boolean;
  /**
   * Whether a dispatch never answers, as the shell's writer does when it is
   * wedged: the frame may have crossed, and nothing at this end will say.
   */
  wedged: boolean;
  /**
   * Whether a dispatch waits for `releaseDispatches`, as the shell's writer
   * can answer after the connection already moved.
   */
  deferred: boolean;
  connection: Pick<
    Connection,
    | 'dispatch'
    | 'onMessage'
    | 'store'
    | 'status'
    | 'onStatus'
    | 'frame'
    | 'settings'
    | 'subscribe'
    | 'unsubscribe'
    | 'refresh'
    | 'claimVaultEnrolment'
  >;
  /** Say something to every composer attached, as the server would. */
  say(message: ServerMessage): void;
  /** Move the connection's status, as a drop or a reconnect does. */
  move(status: ConnectionStatus): void;
  /** Answer the dispatches held while `deferred` was set. */
  releaseDispatches(): void;
  /**
   * Land frames on a seat's own store, which is what the connection holds
   * before any page has folded them into a record.
   */
  hold(slot: SessionSlot, ...updates: SessionUpdate[]): void;
}

/**
 * A connection that records what it was sent and can be made to speak.
 *
 * Only what the composer uses of one, which is also why the composer declares
 * its own narrow type: a fake that had to satisfy the whole `Connection` would
 * be scaffolding nothing in these tests exercises. The stores are the real
 * `Stores`, so a frame held here folds the way it does on a live connection.
 */
export function wire(settings: ClientSettings = DEFAULT_SETTINGS): Wire {
  const sent: Sent[] = [];
  const listeners = new Set<(message: ServerMessage) => void>();
  const frames: Uint8Array[] = [];
  const statuses = new Set<(status: ConnectionStatus) => void>();
  let state: ConnectionStatus = 'open';
  const waiting: (() => void)[] = [];
  const stores = new Stores();
  const streams = new SubjectStreams({
    store: (subject) => stores.get(subject),
    refresh: () => true,
    report: () => {},
  });
  const held: Wire = {
    sent,
    frames,
    takes: true,
    down: false,
    dead: false,
    wedged: false,
    deferred: false,
    connection: {
      claimVaultEnrolment() {
        // The dock's release path claims; this fake's connection is not a
        // device that holds one.
      },
      dispatch(command: Record<string, Record<string, unknown>>) {
        // **A closed socket throws rather than answering**, which is what the
        // composer's send paths guard against; one that died out of sight
        // rejects instead, which is what a caller has to await.
        if (held.down) throw new Error('the socket is closed');
        if (held.dead) return Promise.reject(new Error('the socket is closed'));
        sent.push({ command });
        // A writer that never answers: the connection took the command and
        // nothing at this end will say when - or whether - it crossed.
        if (held.wedged) return new Promise(() => {});
        if (held.deferred) {
          return new Promise((resolve) => {
            waiting.push(() => {
              resolve(null);
            });
          });
        }
        return Promise.resolve(null);
      },
      onMessage(fn: (message: ServerMessage) => void) {
        listeners.add(fn);
        return () => listeners.delete(fn);
      },
      store: (what) => stores.get(what),
      // The take's own three: a page that starts one streams frames here,
      // and the fixtures answer as a live socket does.
      frame(bytes: Uint8Array) {
        if (!held.takes) return false;
        frames.push(bytes);
        return true;
      },
      status: (): ConnectionStatus => state,
      onStatus(fn: (status: ConnectionStatus) => void) {
        statuses.add(fn);
        return () => statuses.delete(fn);
      },
      settings: () => settings,
      // The panel watches the models from its own seat: these tests draw no
      // catalogue, so the subject answers with the empty store's own read.
      subscribe: (what) => stores.open(what),
      unsubscribe: () => {},
      refresh: () => true,
    },
    say(message) {
      // **A record lands in its store through the transport's own rule**, so a
      // test drives the page through the same version and gap logic a live
      // one reads, rather than a placement the double invented, and then
      // every listener hears the frame.
      if (message.kind === 'snapshot') {
        streams.snapshot(message.subject, message.version, message.data);
      }
      if (message.kind === 'patch') {
        streams.patch(message.subject, message.version, message.data);
      }
      for (const fn of listeners) fn(message);
    },
    hold(slot, ...updates) {
      const store = stores.open({ session: slot });
      for (const update of updates) store.push(update);
    },
    move(next) {
      state = next;
      for (const fn of statuses) fn(next);
    },
    releaseDispatches() {
      while (waiting.length > 0) waiting.shift()?.();
    },
  };
  return held;
}
