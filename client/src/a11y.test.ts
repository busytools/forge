import { JSDOM } from 'jsdom';
import type { ComponentProps } from 'svelte';
import { render } from 'svelte/server';
import { describe, expect, it, vi } from 'vitest';

import Board from './board/Board.svelte';
import Call from './chat/Call.svelte';
import type { DispatchAccess, DispatchEntryView } from './chat/dispatches.svelte';
import { leafOf, type ToolLeaf } from './chat/leaves';
import { connectors } from './chat/connectors.svelte';
import { files } from './chat/files.svelte';
import { git } from './chat/git.svelte';
import { mcp } from './chat/mcp.svelte';
import { monitors } from './chat/monitors.svelte';
import { processes } from './chat/processes.svelte';
import { schedules } from './chat/schedules.svelte';
import { subagents } from './chat/subagents.svelte';
import { tasks } from './chat/tasks.svelte';
import Composer from './composer/Composer.svelte';
import LiveRow from './composer/LiveRow.svelte';
import type { ComposerProps, ComposerRecord } from './composer/view';
import { surface } from './browser/surface.svelte';
import type { FileEntry } from './composer/wire';
import FileTree from './components/FileTree.svelte';
import type { TreeRow } from './components/tree';
import { fileIcon, folderIcon, rootIcon } from './files/icons';
import { foldsFor, indexTreeRows } from './files/tree';
import {
  browserHandOffAsk,
  permissionAsk,
  questionAsk,
  record,
  seatRead,
  slackDraftAsk,
  SLOT,
  take,
  vaultAsk,
  vaultBatchAsk,
  wire,
} from './composer/testing';
import Turn from './chat/Turn.svelte';
import Connect from './connect/Connect.svelte';
import { boardWire, homeWire } from './dev/fixture.data';
import type { SubagentCard } from './session/wire';
import type { BoardWire } from './wire/board';
import Document from './doc/Document.svelte';
import Files from './files/Files.svelte';
import Home from './home/Home.svelte';
import Models from './models/Models.svelte';
import Review from './review/Review.svelte';
import ModelsBody from './models/ModelsBody.svelte';
import { modelsWire } from './models/testing';
import type { DictateModelsWire } from './wire/models';
import Palette from './session/Palette.svelte';
import Session from './session/Session.svelte';
import { STUB_TAKE, stubVoice } from './session/testing/palette-voice.svelte';
import Share from './share/Share.svelte';
import TerminalSegment from './chat/TerminalSegment.svelte';
import Terminal from './terminal/Terminal.svelte';
import { setTerminalRecord } from './terminal/record.svelte';
import { handOff, surface as terminalSurface } from './terminal/surface.svelte';
import { untouched } from './shell/testing/router-mount';
import { violationsOf } from './testing/axe';
import { updateState } from './update/state';
import VaultPage from './vault/VaultPage.svelte';
import type { BiometricEnrolment, HomeWire } from './wire/home';
import { DEFAULT_SETTINGS } from './wire/types';

/**
 * The browser's link, as the surface's own gate: a page draws the takeover
 * only when the link says it can, and a server render installs none. The
 * open-takeover render below needs that gate open, and nothing else here
 * reaches the link.
 */
vi.mock('./browser/link', async (importOriginal) => {
  const actual = await importOriginal<typeof import('./browser/link')>();
  return { ...actual, drawsSurface: (): boolean => true };
});

type ModelsProps = ComponentProps<typeof ModelsBody>;

/** The props the models page asks for, inert under axe. */
function modelsProps(wire: DictateModelsWire, extra: Partial<ModelsProps> = {}): ModelsProps {
  return { wire, mark: null, ...extra };
}

/** Every violation id, which is what a failure should name. */
const idsOf = (html: string) => violationsOf(html).then((found) => found.map((v) => v.id));

/**
 * A button with no accessible name, so the instrument has something to find.
 *
 * **This is the file's positive control.** An empty violations array from a
 * runner that never ran reads exactly like a clean page, and every other test
 * here asserts emptiness.
 */
function PlantedViolation() {
  return '<button></button>';
}

describe('axe over the rendered pages', () => {
  it('catches a violation when one is planted', async () => {
    const html = PlantedViolation();
    expect(await idsOf(html)).toContain('button-name');
  });

  it('draws the home with no violations', async () => {
    const html = render(Home, { props: { wire: homeWire, address: '127.0.0.1:8790' } }).body;
    expect(await idsOf(html)).toEqual([]);
  });

  it('draws a project board with no violations', async () => {
    // The fixture's board is empty, which is one of its states; a row that
    // waits on the reader is the other state the page draws controls in.
    const first = boardWire.projects[0];
    if (first === undefined) throw new Error('the fixture holds no project');
    const withWaiting: BoardWire = {
      projects: [
        {
          ...first,
          rows: [
            {
              task: {
                id: 't1',
                project_name: 'proj',
                subject: 'a row waiting on the reader',
                active_form: null,
                detail: null,
                status: 'waiting' as const,
                owner: null,
                parent: null,
                waiting_on: {
                  kind: 'user' as const,
                  detail: 'the mockup',
                  on: [],
                  verification: true,
                },
                estimate: null,
                rank: null,
                verify: 'user' as const,
                // A look with a reference and an artifact, so the card's new
                // link and door markup is under axe rather than absent.
                links: [
                  {
                    kind: 'pr' as const,
                    label: 'PR #2425',
                    target: 'https://example.invalid/pull/2425',
                  },
                  {
                    kind: 'path' as const,
                    label: 'the board page',
                    target: 'https://example.invalid/board',
                  },
                ],
                kind: 'finite',
                version: 1,
                archived_at: null,
                created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
                updated_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
              },
              worked_secs: 300,
              updated_secs_ago: 60,
              owner_live: true,
              wait_secs: null,
              marks: {
                ready: false,
                in_review: false,
                overdue: false,
                stale: false,
                to_close: false,
              },
              rollup: null,
              parent_subject: null,
              blocks: [],
              history: [],
              history_total: 0,
            },
          ],
        },
      ],
    };
    const html = render(Board, {
      props: {
        wire: homeWire,
        board: { wire: withWaiting, refused: null },
        org: 'TestOrg',
        project: 'proj',
      },
    }).body;
    expect(await idsOf(html)).toEqual([]);
  });

  /**
   * The header's update line is a control, and the plain home draws it only
   * when an update is available - so this is the render that puts it in front
   * of axe. The store is left as it was found: it is shared by every test in
   * this file.
   */
  it('draws the home with an update available, with no violations', async () => {
    updateState.set({ stage: 'available', version: '9.9.9' });
    try {
      const html = render(Home, { props: { wire: homeWire, address: '127.0.0.1:8790' } }).body;
      expect(html, 'the control the update line draws was not rendered').toContain(
        'v9.9.9 available',
      );
      expect(await idsOf(html)).toEqual([]);
    } finally {
      updateState.set({ stage: 'current' });
    }
  });

  it('draws the connect screen with no violations', async () => {
    const html = render(Connect, {
      props: { settings: DEFAULT_SETTINGS, onconnect: () => {} },
    }).body;
    expect(
      html,
      'the connect screen drew a dictation mic: it has no box for a take and no [dictate] read',
    ).not.toContain('aria-label="dictate"');
    expect(html, 'the connect screen drew a mic control').not.toMatch(/class="[^"]*\bmic\b/);
    expect(await idsOf(html)).toEqual([]);
  });

  /**
   * **The share sheet's idle form**, and its two other drawn states are
   * covered by the mount test that can reach them: an upload in flight and a
   * failure with its retry cannot be server-rendered, so `share.test.ts`
   * audits those through the same harness. The progress bar's missing
   * accessible name was the serious finding this page owed.
   */
  it('draws the share sheet with no violations', async () => {
    const html = render(Share, {
      props: {
        connection: untouched(),
        seats: [SLOT],
        shared: {
          files: [{ path: '/cache/share/1/photo.jpg', name: 'photo.jpg', size: 10, mime: null }],
          error: null,
          empty: false,
          text: null,
        },
        onclose: () => {},
      },
    }).body;
    expect(await idsOf(html)).toEqual([]);
  });

  /**
   * The composer's states, because the dock's rows ARE the interaction: a
   * caret was the whole of its selection state until the row carried
   * `aria-selected`, and a caret announces nothing.
   */
  it('draws the composer with no violations', async () => {
    // Inside the landmark its page gives it: the composer is a slot in the
    // session page's own `<main>`, and rendered alone every one of its states
    // reports the page-level `region` rule instead of anything about itself.
    const draw = (held: ComposerRecord, dictation = false, voice = false) =>
      `<main>${
        render(Composer, {
          props: {
            record: held,
            slot: SLOT,
            seat: seatRead(),
            refused: null,
            connection: wire().connection,
            dictation,
            voice,
            reading: false,
          } satisfies ComposerProps,
        }).body
      }</main>`;

    expect(await idsOf(draw(record())), 'the box').toEqual([]);
    expect(await idsOf(draw(record(), true)), 'the box with the mic').toEqual([]);
    expect(
      await idsOf(draw(record(), true, true)),
      'the box with the mic and the voice switch',
    ).toEqual([]);
    expect(await idsOf(draw(record({ pending_asks: [permissionAsk()] }))), 'a permission').toEqual(
      [],
    );
    expect(await idsOf(draw(record({ pending_asks: [questionAsk()] }))), 'a question').toEqual([]);
    expect(await idsOf(draw(record({ pending_asks: [slackDraftAsk()] }))), 'a held post').toEqual(
      [],
    );
    expect(await idsOf(draw(record({ pending_asks: [vaultAsk()] }))), 'a held vault call').toEqual(
      [],
    );
    const lockedSingle = draw(record({ pending_asks: [vaultAsk({ needs_unlock: true })] }));
    expect(await idsOf(lockedSingle), 'a locked vault call with its masked fields').toEqual([]);
    expect(lockedSingle, 'the locked single card draws no item line').not.toContain('item:');
    expect(lockedSingle, 'nor any decrypted item name').not.toContain('bank');
    expect(lockedSingle, 'only the id the core named').toContain('id: cipher-id');
    expect(
      await idsOf(draw(record({ pending_asks: [vaultBatchAsk()] }))),
      'a held vault batch',
    ).toEqual([]);
    const lockedBatch = draw(record({ pending_asks: [vaultBatchAsk({ needs_unlock: true })] }));
    expect(await idsOf(lockedBatch), 'a locked vault batch with its unlock fields').toEqual([]);
    expect(lockedBatch, 'the locked batch names the caller-supplied folder-create name').toContain(
      'item: Finance',
    );
    expect(
      lockedBatch.replaceAll('cipher-bank', ''),
      'nor any decrypted item name beyond its cipher id',
    ).not.toContain('bank');
    expect(lockedBatch, 'nor the other decrypted names').not.toContain('old forum');
    expect(lockedBatch, 'and names the ids the core sent').toContain('id: cipher-bank');
    expect(
      await idsOf(draw(record({ pending_asks: [vaultBatchAsk({ actions: [] })] }))),
      'a vault batch whose actions did not narrow',
    ).toEqual([]);
    expect(
      await idsOf(
        draw(
          record({
            composer: { take: take(), notice: null, machine: null },
          }),
        ),
      ),
      'a take recording',
    ).toEqual([]);
    expect(
      await idsOf(
        draw(
          record({
            composer: {
              take: take({ phase: 'transcribing', progress: [2, 6] }),
              notice: null,
              machine: null,
            },
          }),
        ),
      ),
      'a take transcribing',
    ).toEqual([]);
  });

  /**
   * **The takeover's bar draws over the composer**, and the closed render
   * never reached it: a regression in the bar's own semantics was unpinned
   * (#2571). **The bar's own names are asserted**, and the role is held with
   * a tab list so the arrows and the page label are in the audited markup
   * too, not only the bar's empty state. The surface state is left as it was
   * found, the way the store's other case in this file leaves it.
   */
  it('draws the open browser takeover with no violations', async () => {
    const was = {
      phase: surface.phase,
      profile: surface.profile,
      tab: surface.tab,
      seat: surface.seat,
      viewer: surface.viewer,
      controller: surface.controller,
      nav: surface.nav,
      tabs: surface.tabs,
    };
    surface.phase = 'live';
    surface.profile = 'Busytools/default';
    surface.tab = 2;
    surface.seat = SLOT;
    surface.viewer = 7;
    surface.controller = 7;
    surface.nav = { can_back: true, can_forward: true };
    surface.tabs = {
      profile: 'Busytools/default',
      id: 1,
      up: true,
      connected: true,
      closing_at_ms: null,
      rows: [
        {
          number: 2,
          title: 'the sign-in page',
          url: 'https://example.com/',
          owner: SLOT,
          person: false,
          opener: null,
          state: 'held',
          dialog: null,
        },
        {
          number: 3,
          title: '',
          url: 'https://example.org/',
          owner: SLOT,
          person: false,
          opener: null,
          state: 'idle',
          dialog: null,
        },
      ],
    };
    try {
      const html = `<main>${
        render(Composer, {
          props: {
            record: record({ pending_asks: [browserHandOffAsk()] }),
            slot: SLOT,
            seat: seatRead(),
            refused: null,
            connection: wire().connection,
            dictation: false,
            voice: false,
            reading: false,
          } satisfies ComposerProps,
        }).body
      }</main>`;
      // **The server render is where the composer's own inert is proved**:
      // the bar's mount walk covers it in a browser, so the mounted test
      // cannot tell the attribute from the walk.
      expect(html, 'the composer behind the picture is inert').toMatch(
        /<div class="surf[^"]*"[^>]*\binert\b/,
      );
      for (const name of [
        'aria-label="the browser takeover"',
        'aria-label="back"',
        'aria-label="forward"',
        'class="hf-sub"',
        'back to chat',
        'release control',
        'Done',
        'Not now',
      ]) {
        expect(html, `the bar draws ${name}`).toContain(name);
      }
      expect(await idsOf(html)).toEqual([]);
    } finally {
      surface.phase = was.phase;
      surface.profile = was.profile;
      surface.tab = was.tab;
      surface.seat = was.seat;
      surface.viewer = was.viewer;
      surface.controller = was.controller;
      surface.nav = was.nav;
      surface.tabs = was.tabs;
    }
  });

  it('draws a turn of the conversation with no violations', async () => {
    // A turn is where the chat's interactive elements are: a disclosure per
    // call, with the status mark beside it. The list itself is `virtua`'s and
    // mounts only in a browser, so what is checked here is the markup the
    // chat owns.
    const html = render(Turn, {
      props: {
        turn: {
          key: 't1',
          live: false,
          messages: [
            {
              type: 'user',
              message: { role: 'user', content: [{ type: 'text', text: 'run the gate' }] },
              uuid: 'u1',
            },
            {
              type: 'assistant',
              message: {
                id: 'm1',
                role: 'assistant',
                model: 'claude-opus-5',
                content: [
                  { type: 'text', text: 'running it now' },
                  {
                    type: 'tool_use',
                    id: 'c1',
                    name: 'Bash',
                    input: { command: 'just check' },
                  },
                ],
              },
            },
            {
              type: 'user',
              message: {
                role: 'user',
                content: [{ type: 'tool_result', tool_use_id: 'c1', content: 'all green' }],
              },
              uuid: 'r1',
            },
            // Peer traffic is a disclosure per row now, so the check runs over
            // every row kind the lane draws: an arrival, a send with the ack
            // its result carried, a failure, and the two verb cards.
            {
              type: 'user',
              message: {
                role: 'user',
                content: [
                  {
                    type: 'text',
                    text: "[Message id=m-a11y from agent 'forge/steward' (org 'Busytools')]\n\npicking it up",
                  },
                ],
              },
              uuid: 'p1',
            },
            {
              type: 'assistant',
              message: {
                id: 'm2',
                role: 'assistant',
                model: 'claude-opus-5',
                content: [
                  {
                    type: 'tool_use',
                    id: 's1',
                    name: 'agents__send_message',
                    input: {
                      org: 'Busytools',
                      project: 'forge',
                      label: 'steward',
                      message: 'the render half is done',
                    },
                  },
                  {
                    type: 'tool_use',
                    id: 's2',
                    name: 'agents__whoami',
                    input: {},
                  },
                  {
                    type: 'tool_use',
                    id: 's3',
                    name: 'agents__list',
                    input: {},
                  },
                ],
              },
            },
            {
              type: 'user',
              message: {
                role: 'user',
                content: [
                  {
                    type: 'tool_result',
                    tool_use_id: 's1',
                    content:
                      '{"status":"sent","id":"m-7f3a92e0","to":{"org":"Busytools","project":"forge","label":"steward"}}',
                  },
                  {
                    type: 'tool_result',
                    tool_use_id: 's2',
                    content:
                      '{"name":"forge","org":"Busytools","path":"/tmp/forge","status":"running","slot":{"org":"Busytools","project":"forge","label":"orchestrator"}}',
                  },
                  {
                    type: 'tool_result',
                    tool_use_id: 's3',
                    content:
                      '[{"label":"orchestrator","project":"forge","path":"/tmp/forge","status":"running","slot":{"org":"Busytools","project":"forge","label":"orchestrator"}}]',
                  },
                ],
              },
              uuid: 'r2',
            },
            {
              type: 'user',
              message: {
                role: 'user',
                content: [
                  {
                    type: 'text',
                    text: "[Message to agent 'companies' (org 'Busytools') failed to deliver: channel closed]",
                  },
                ],
              },
              uuid: 'p2',
            },
            // A sub-agent's ending that carries its report is a folded row
            // (#3206). This walk sees it closed, which is the summary's state:
            // the preview renders a link as its words, so no tab stop is
            // nested inside it. The open report and its table door are walked
            // by Notice.mount.test, which mounts and opens the row.
            {
              type: 'system',
              subtype: 'task_notification',
              task_id: 't-a11y',
              tool_use_id: 'toolu-a11y-ending',
              status: 'completed',
              output_file: '',
              summary:
                '## Findings\n\nSee <https://example.com/x>.\n\n| # | Severity | Defect |\n|---|---|---|\n| 1 | Important | a window never exercised |\n\n## Verdict\n\nFix before merge.',
              uuid: 'n-a11y',
              session_id: 's-a11y',
            },
            // A hook's own run is a disclosure as well - a summary that opens
            // onto the whole of what the hook printed - so the check runs over
            // it too.
            {
              type: 'system',
              subtype: 'hook_started',
              hook_id: 'h1',
              hook_name: 'PostToolUse:Edit',
              hook_event: 'PostToolUse',
              uuid: 'h1',
            },
            {
              type: 'system',
              subtype: 'hook_response',
              hook_id: 'h1',
              hook_name: 'PostToolUse:Edit',
              hook_event: 'PostToolUse',
              output: 'format check failed',
              stdout: 'format check failed',
              stderr: '',
              exit_code: 2,
              outcome: 'error',
              uuid: 'h2',
            },
            // And a session start's row, which is the disclosure those hooks
            // gather under: a summary of its own, opening onto them.
            {
              type: 'system',
              subtype: 'hook_started',
              hook_id: 'h3',
              hook_name: 'SessionStart:startup',
              hook_event: 'SessionStart',
              uuid: 'h3',
            },
            {
              type: 'system',
              subtype: 'hook_response',
              hook_id: 'h3',
              hook_name: 'SessionStart:startup',
              hook_event: 'SessionStart',
              output: 'memory index loaded',
              stdout: 'memory index loaded',
              stderr: '',
              exit_code: 0,
              outcome: 'success',
              uuid: 'h4',
            },
          ],
        },
      },
    }).body;
    // Every kind of row carries its own mark, so together they say the rows
    // were really there for the check.
    for (const [mark, what] of [
      ['i-inbox', 'the arrival'],
      ['i-plane', 'the send and the failure'],
      ['i-badge', 'whoami'],
      ['i-users', 'list'],
    ] as const) {
      expect(html, `${what} drew, so axe saw it`).toContain(mark);
    }
    // **What axe audits here is the row CLOSED.** Everything inside a closed
    // `<details>` is out of the tree axe walks, which is the state the row is
    // drawn in until a reader opens it and so the state worth checking - the
    // body is a `<div class="term">` of text today, and an element axe cares
    // about put in there would be checked by nothing until it is opened.
    expect(html, 'and the hook run drew, so axe saw that too').toContain('class="leaf hookrow"');
    expect(html, "and the session start's row drew").toContain('class="leaf hookgroup"');
    // **The ending row is a shape of its own**, and this is the only walk
    // that sees it closed on a real page: assert it drew rather than trusting
    // an empty violations list over a row that never mounted.
    expect(html, 'and the task ending drew').toContain('class="leaf ending"');
    // Inside the landmark the session page puts it in: the column is a region
    // of that page rather than a page, and axe reports content outside one.
    expect(await idsOf(`<main>${html}</main>`)).toEqual([]);
  });

  it('draws an open dispatch row in each state with no violations', async () => {
    const leaf: ToolLeaf = {
      id: 'toolu_task',
      row: { kind: 'family', family: 'tool' },
      name: 'Task',
      title: 'review the fold',
      command: null,
      status: 'completed',
      backgrounded: false,
      note: null,
      stop: null,
      body: [{ kind: 'text', text: 'Report: **closed**.' }],
      mutation: null,
      decision: null,
      forge: null,
      skill: null,
      image: null,
      imageNote: null,
    };
    const card: SubagentCard = {
      name: 'review the fold',
      dispatch_id: 'toolu_task',
      agent_type: 'code-reviewer',
      running: true,
      failed: false,
      backgrounded: false,
      ended_at: null,
      calls: 1,
      tail: [],
      usage: null,
    };
    const ownCall = {
      type: 'assistant',
      uuid: 'a-dispatch',
      parent_tool_use_id: null,
      message: {
        role: 'assistant',
        content: [
          {
            type: 'tool_use',
            id: 'toolu_task',
            name: 'Task',
            input: { description: 'review the fold', prompt: 'do the thing' },
          },
        ],
      },
    };
    const started = {
      type: 'system',
      subtype: 'task_started',
      uuid: 'own-started',
      tool_use_id: 'toolu_task',
      task_id: 'task-9',
      spawn_depth: 1,
      task_type: 'local_agent',
    };
    const line = {
      type: 'assistant',
      uuid: 'p1',
      parent_tool_use_id: 'toolu_task',
      message: { role: 'assistant', content: [{ type: 'text', text: 'the line' }] },
    };
    const call = {
      type: 'assistant',
      uuid: 'a-call',
      parent_tool_use_id: 'toolu_task',
      message: {
        role: 'assistant',
        content: [{ type: 'tool_use', id: 'c1', name: 'Bash', input: { command: 'echo hi' } }],
      },
    };
    const result = {
      type: 'user',
      uuid: 'r-call',
      parent_tool_use_id: 'toolu_task',
      message: {
        role: 'user',
        content: [{ type: 'tool_result', tool_use_id: 'c1', content: 'hi' }],
      },
    };
    const ended = {
      type: 'system',
      subtype: 'task_notification',
      uuid: 'own-ended',
      tool_use_id: 'toolu_task',
      task_id: 'task-9',
      output_file: '/tmp/out.jsonl',
      status: 'completed',
      summary: 'done',
    };
    const messages = [ownCall, started, line, call, result, ended];
    const view = (over: Partial<DispatchEntryView>): DispatchEntryView => ({
      messages: [],
      cursor: null,
      state: 'loading',
      earlierInFlight: false,
      loaded: false,
      earlierError: null,
      ...over,
    });
    const cases: [string, DispatchEntryView, string][] = [
      ['loading', view({}), 'Loading agent transcript...'],
      ['ready', view({ messages, cursor: 'u:c1', state: 'ready', loaded: true }), 'Load earlier'],
      [
        'earlier in flight',
        view({ messages, cursor: 'u:c1', state: 'ready', loaded: true, earlierInFlight: true }),
        'Loading earlier...',
      ],
      [
        'earlier error',
        view({
          messages,
          cursor: 'u:c1',
          state: 'ready',
          loaded: true,
          earlierError: 'Could not load earlier frames',
        }),
        'Could not load earlier frames',
      ],
      ['empty', view({ state: 'empty', loaded: true }), 'No agent transcript yet'],
      [
        'unavailable',
        view({ state: 'unavailable', loaded: true }),
        'Agent transcript not available',
      ],
      ['failed', view({ state: 'failed', loaded: true }), 'Could not load the agent transcript'],
    ];
    subagents.sync([card]);
    try {
      for (const [name, entry, marker] of cases) {
        const binding: DispatchAccess = {
          open: () => undefined,
          close: () => undefined,
          earlier: () => undefined,
          view: () => entry,
        };
        const html = render(Call, {
          props: { k: `dispatch-${name}`, call: leaf, open: true, dispatch: binding },
        }).body;
        expect(html, `${name} drew the open row`).toContain('review the fold');
        expect(html, `${name} drew its state, so axe saw it`).toContain(marker);
        expect(await idsOf(`<main>${html}</main>`), `${name} has no axe violations`).toEqual([]);
      }
    } finally {
      subagents.sync(null);
    }
  });

  it('draws an open Bash row with its edit diff and no violations', async () => {
    const leaf = leafOf(
      'toolu_bash_diff',
      'Bash',
      { command: './scripts/format.sh' },
      { type: 'tool_result', content: 'formatted' },
      {
        bashEditDiff: {
          files: [
            {
              filePath: 'src/new.ts',
              created: true,
              hunks: [
                {
                  oldStart: 0,
                  oldLines: 0,
                  newStart: 1,
                  newLines: 1,
                  lines: ['+export const fresh = true;'],
                },
              ],
            },
            {
              filePath: 'src/old.ts',
              deleted: true,
              hunks: [
                {
                  oldStart: 1,
                  oldLines: 1,
                  newStart: 0,
                  newLines: 0,
                  lines: ['-export const old = true;'],
                },
              ],
            },
          ],
          moreFiles: 2,
          changedFiles: ['src/new.ts', 'src/old.ts', 'build/huge.bin'],
          unavailable: true,
        },
      },
    );
    const html = render(Call, {
      props: { k: 'bash-diff-a11y', call: leaf, open: true },
    }).body;
    for (const [mark, what] of [
      ['class="filehead"', 'the file headers'],
      ['<span class="fh-chip new">created</span>', 'the created chip'],
      ['<span class="fh-chip del">deleted</span>', 'the deleted chip'],
      ['class="patchline"', 'the caption'],
      ['diff unavailable', 'the unavailable note'],
      ['changed: src/new.ts, src/old.ts, build/huge.bin', 'the changed paths'],
    ] as const) {
      expect(html, `${what} drew, so axe saw them`).toContain(mark);
    }
    expect(await idsOf(`<main>${html}</main>`), 'the open Bash diff has no axe violations').toEqual(
      [],
    );
  });

  it('draws the session page with no violations', async () => {
    const html = render(Session, {
      props: {
        slot: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
        connection: untouched(),
        wire: homeWire,
      },
    }).body;
    expect(await idsOf(html)).toEqual([]);
  });

  /**
   * **The terminal's own markup is drawn and checked**: the bar, the state in
   * words, the read region and the parked hand-off's reason on the raised
   * surface, and the strip's row with and without a terminal.
   */
  it('draws the terminal surface and its strip row with no violations', async () => {
    const summary = {
      id: 1,
      shell: '/bin/zsh',
      cwd: '/tmp',
      alive: true,
      state: { running: false },
      held: true,
    };
    setTerminalRecord(SLOT, summary);
    terminalSurface.phase = 'live';
    terminalSurface.seat = SLOT;
    terminalSurface.id = 1;
    terminalSurface.cols = 80;
    terminalSurface.rows = 24;
    terminalSurface.seq = 0;
    handOff.current = {
      id: 'ask-1',
      reason: 'the sudo password',
      terminal: 1,
      line: null,
      sending: false,
      respond: () => {},
    };
    const surfaceHtml = render(Terminal, {
      props: { connection: untouched(), seat: SLOT },
    }).body;
    expect(await idsOf(surfaceHtml)).toEqual([]);
    expect(surfaceHtml).toContain('the sudo password');
    expect(surfaceHtml).not.toContain('typing is hidden');

    // The row lives inside the session page's own landmarks; the fragment is
    // wrapped in one so the check is the row's markup, not its page.
    const row = render(TerminalSegment, { props: { slot: SLOT } }).body;
    expect(await idsOf(`<main>${row}</main>`)).toEqual([]);

    // A seat with no terminal still draws its start door.
    setTerminalRecord(SLOT, null);
    const start = render(TerminalSegment, { props: { slot: SLOT } }).body;
    expect(await idsOf(`<main>${start}</main>`)).toEqual([]);
    expect(start).toContain('start');

    handOff.current = null;
    terminalSurface.phase = 'closed';
    terminalSurface.seat = null;
    terminalSurface.id = null;
  });

  /**
   * The review page before its read lands: the state a server render draws,
   * the same way the session page's is drawn above. Its populated states are
   * the subscription's, which a server render does not run.
   */
  it('draws the review page with no violations', async () => {
    const html = render(Review, {
      props: {
        slot: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
        connection: untouched(),
        dictation: false,
      },
    }).body;
    expect(await idsOf(html)).toEqual([]);
  });

  /**
   * The files page before its read lands, the review page's own shape: the
   * populated states are the subscription's, which a server render does not
   * run.
   */
  it('draws the files page with no violations', async () => {
    const html = render(Files, {
      props: {
        slot: { org: 'TestOrg', project: 'proj', label: 'orchestrator' },
        connection: untouched(),
        dictation: false,
      },
    }).body;
    expect(await idsOf(html)).toEqual([]);
  });

  /**
   * The folded tree, which is the first state a screen reader meets: a
   * folder holding a file says it is closed, a folder holding only folders
   * says it is open, and the keyboard's row keeps its mark through a fold.
   */
  it('draws the folded tree with its closed rows named, with no violations', async () => {
    const entries: FileEntry[] = [
      'client/src/files/Files.svelte',
      'client/package.json',
      'crates/forge-server/src/surface.rs',
      'README.md',
    ].map((relPath) => ({
      relPath,
      relPathLower: relPath.toLowerCase(),
      basenameLower: (relPath.split('/').pop() ?? relPath).toLowerCase(),
      depth: relPath.split('/').length - 1,
    }));
    const closed = foldsFor(entries, '', new Map());
    const draw = (shut: ReadonlySet<string>, foldable = true): string =>
      render(FileTree, {
        props: {
          rows: indexTreeRows(entries, shut),
          heading: 'Tree',
          label: "the seat's tree",
          count: entries.length,
          closed: shut,
          here: null,
          active: 'client',
          foldable,
          icon: (row: TreeRow<unknown>) =>
            row.kind === 'file' ? fileIcon(row.path) : folderIcon(row.path, true),
          root: { name: 'proj', path: '/proj/forge', icon: rootIcon('/proj/forge') },
          ondir: () => {},
          onfile: () => {},
        },
      }).body;
    const html = draw(closed);
    const doc = new JSDOM(html).window.document;
    const row = (path: string): Element | null => doc.querySelector(`[data-path="${path}"]`);
    expect(
      row('client')?.getAttribute('aria-expanded'),
      'a folder holding a file starts shut',
    ).toBe('false');
    expect(
      row('crates')?.getAttribute('aria-expanded'),
      'a folder holding only folders starts open',
    ).toBe('true');
    expect(
      row('client')?.classList.contains('key'),
      'the keyboard mark is on the active row, not any row',
    ).toBe(true);
    expect(
      row('client')?.querySelector('img.rv-icon')?.getAttribute('alt'),
      'glyphs are decorative',
    ).toBe('');
    const root = doc.querySelector('.rv-root');
    expect(root?.querySelector('.rv-rootname')?.textContent, 'the root row draws the project').toBe(
      'proj',
    );
    expect(
      root?.querySelector('img.rv-icon')?.getAttribute('alt'),
      'the root glyph is decorative too',
    ).toBe('');
    expect(
      (root?.querySelector('img.rv-icon')?.getAttribute('src') ?? '').split('?')[0],
      'the root glyph is the theme root folder',
    ).toMatch(/\/folder-root-open\.svg$/);
    expect(await idsOf(html)).toEqual([]);

    // Under a filter the folder rows are a match list's, not controls.
    const filtered = new JSDOM(draw(foldsFor(entries, 'surface', new Map()), false)).window
      .document;
    const plain = filtered.querySelector('[data-path="crates"]');
    expect(plain?.tagName, 'a filtered folder row is not a control').toBe('DIV');
    expect(plain?.hasAttribute('aria-expanded'), 'and announces no disclosure').toBe(false);
    expect(plain?.querySelector('.rv-arw')?.textContent, 'and draws no chevron').toBe('');
    expect(await idsOf(filtered.body.innerHTML)).toEqual([]);
  });

  /**
   * The strip with every row populated, which is where the inspector's
   * sections live now. Rendered with NO turn pinned, which is also the shape
   * an idle seat draws - the case the strip had no rendering for at all
   * before it outlived the turn.
   *
   * The header's facts row and the account chip's popover are NOT in this
   * file's set: the chip lives in the header, and the header is `Session`'s,
   * which no server render can populate. Worth closing when a page can be
   * mounted in a test with a record.
   */
  /**
   * **The live row** is the strip's successor, and it draws the same segments
   * as a list of doors. Rendered with NO turn, which is also the shape an idle
   * seat draws - the case the row would otherwise have no rendering for.
   */
  it('draws the live row with every chip, with no violations', async () => {
    seedStrip(true);
    try {
      const html = render(LiveRow, { props: { info: null, slot: SLOT } }).body;
      for (const [mark, what] of [
        ['i-subagents', 'the agents chip'],
        ['i-processes', 'the processes chip'],
        ['i-gotify', 'the connectors chip'],
        ['i-schedules', 'the schedules chip'],
        ['i-mcp', 'the servers chip'],
        ['i-git', 'the tree chip'],
        ['i-tasks', 'the tasks chip'],
        ['i-monitors', 'the monitors chip'],
      ] as const) {
        expect(html, `${what} drew, so axe saw it`).toContain(mark);
      }
      const page = new JSDOM(`<main>${html}</main>`).window.document;
      const list = page.querySelector('[role="list"]');
      expect(list, 'the chips are not a list').not.toBeNull();
      for (const item of page.querySelectorAll('[data-chip]')) {
        if (item.firstElementChild === null) continue;
        // A chip is a door: a button that opens its panel, or a real link
        // where the segment's own read lives on a page. **The browser badge's
        // note is the one doorless chip**: a page with no browser link says so
        // instead of offering a door that cannot open (its own test pins it).
        const door = item.querySelector('button, a');
        if (door === null) {
          expect(item.textContent, 'a doorless chip is the browser note').toContain(
            'cannot show the browser',
          );
          continue;
        }
        const name = (door?.getAttribute('aria-label') ?? door?.textContent ?? '').trim();
        expect(name, 'a drawn chip has no readable name').not.toBe('');
      }
      expect(await idsOf(`<main>${html}</main>`)).toEqual([]);
    } finally {
      seedStrip(false);
    }
  });

  /**
   * **The palette's open dialog**, which no other case renders: the session
   * page draws it closed, so its combobox roles, the listbox's options and
   * the dialog's name would otherwise go unguarded.
   */
  it('draws the open command palette with no violations', async () => {
    const body = render(Palette, {
      props: {
        open: true,
        wire: homeWire,
        slot: SLOT,
        connection: untouched(),
        sessionId: 'd4f70669-1f2a-4c88',
        onclose: () => undefined,
        onpeek: () => undefined,
        voice: null,
      },
    }).body;
    expect(await violationsOf(body)).toEqual([]);
  });

  /**
   * **The palette's take row**, which no live render here reaches: the card
   * that takes the input's place, the mic beside it and the live row class -
   * all under axe.
   */
  it('draws the palette with a running take and no violations', async () => {
    const body = render(Palette, {
      props: {
        open: true,
        wire: homeWire,
        slot: SLOT,
        connection: untouched(),
        sessionId: 'd4f70669-1f2a-4c88',
        onclose: () => undefined,
        onpeek: () => undefined,
        voice: stubVoice({ active: true, phase: 'recording', take: STUB_TAKE }, SLOT),
      },
    }).body;
    expect(body, 'the take card drew, so axe saw it').toContain('abandon the take');
    expect(await violationsOf(body)).toEqual([]);
  });

  it('draws the models page with no violations', async () => {
    const html = render(ModelsBody, { props: modelsProps(modelsWire) }).body;
    expect(html, 'the rows drew, so axe saw them').toContain(
      'cohere-transcribe-03-2026-Q4_K_M.gguf',
    );
    expect(html, 'and the voices line drew').toContain('voices the model carries');
    expect(await idsOf(html)).toEqual([]);
  });

  /**
   * **The mid-load and failed chips**, the dictation-only shape and the
   * empty box are states the ordinary render does not reach, so each gets a
   * case of its own in front of axe.
   */
  it('draws the mid-load and failed chips with no violations', async () => {
    const html = render(ModelsBody, {
      props: modelsProps({
        ...modelsWire,
        in_use: modelsWire.in_use.map((model, at) =>
          at === 0
            ? { ...model, state: 'verifying' as const }
            : at === 1
              ? {
                  ...model,
                  state: {
                    downloading: { downloaded: 42, total: 100, resumed_from: null },
                  } as const,
                }
              : { ...model, state: { failed: { other: { message: 'boom' } } } as const },
        ),
      }),
    }).body;
    expect(html).toContain('verifying');
    expect(html).toContain('fetching 42%');
    expect(html).toContain('failed');
    expect(await idsOf(html)).toEqual([]);
  });

  /**
   * **Catching up and held updates draw inside the page's one main landmark.**
   * A second `<main>` above the record reported duplicate-main to axe and
   * doubled the page root's padding.
   */
  it('draws the catching-up and held notices inside a single main, with no violations', async () => {
    const html = render(ModelsBody, {
      props: modelsProps(modelsWire, { resyncing: true, held: 2 }),
    }).body;
    expect(html).toContain('Catching up with the server...');
    expect(html).toContain('2 server updates for the models could not be read and were kept');
    expect([...html.matchAll(/<main\b/g)].length, 'one main landmark').toBe(1);
    expect(await idsOf(html)).toEqual([]);
  });

  /** `[tts]` off: two rows and the dictation note, with no speaking row. */
  it('draws the dictation-only page with no violations', async () => {
    const html = render(ModelsBody, {
      props: modelsProps({
        ...modelsWire,
        in_use: modelsWire.in_use.filter((model) => model.role !== 'speaking'),
        speaking: { enabled: false, models_dir: null, voices: [], voice: '' },
      }),
    }).body;
    expect(html).toContain('s1-mini-f16.gguf');
    expect(html).not.toContain('model_quantized.onnx');
    expect(html).not.toContain('voices the model carries');
    expect(await idsOf(html)).toEqual([]);
  });

  /** Nothing in use: the empty box naming the key. */
  it('draws the models page with nothing in use, with no violations', async () => {
    const html = render(ModelsBody, {
      props: modelsProps({
        ...modelsWire,
        enabled: false,
        in_use: [],
        speaking: { enabled: false, models_dir: null, voices: [], voice: '' },
      }),
    }).body;
    expect(html).toContain('no model is in use');
    expect(html).toContain('[dictate] enabled');
    expect(await idsOf(html)).toEqual([]);
  });

  /** The route before the first read lands: the page's own loading state. */
  it('draws the models route waiting for its read, with no violations', async () => {
    const html = render(Models, { props: { connection: null } }).body;
    expect(html).toContain('Reading the models');
    expect(await idsOf(html)).toEqual([]);
  });

  /**
   * **The vault page as a server render reaches it.** The gate read and the
   * forms are mount-only states (the page's own mount tests audit those
   * through the same harness); what a server render can draw is the loading
   * line, the no-vault sentence, the locked session with an enrolment list
   * and the two clients-block endings.
   */
  it('draws the vault page in its server-rendered states with no violations', async () => {
    const draw = (wire: HomeWire | null): string =>
      render(VaultPage, { props: { connection: untouched(), wire, mark: null } }).body;
    const withList = (
      vault: { locked: boolean; idle_minutes: number | null } | null,
      biometric: HomeWire['biometric'],
    ): HomeWire => ({ ...homeWire, vault, biometric });
    const enrolled: BiometricEnrolment = {
      id: '11111111-2222-4333-8444-555555555555',
      device: 'Chrome on macOS (3f2a9c1b)',
      created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
      purposes: [
        {
          purpose: 'vault',
          created_at: { secs_since_epoch: 0, nanos_since_epoch: 0 },
          last_used_at: null,
        },
      ],
    };

    const loading = draw(null);
    expect(loading, 'the pending line drew').toContain('Reading the vault...');
    expect(await idsOf(loading), 'the loading state has no axe violations').toEqual([]);

    const none = draw(withList(null, { outcome: 'read', value: [] }));
    expect(none, 'the no-vault sentence drew').toContain(
      'No [vault] is configured, so there is no session to enrol against.',
    );
    expect(await idsOf(none), 'the no-vault state has no axe violations').toEqual([]);

    const empty = draw(
      withList({ locked: true, idle_minutes: 15 }, { outcome: 'read', value: [] }),
    );
    expect(empty, 'the locked session row drew').toContain('locked');
    expect(empty, 'the empty clients box drew').toContain('No client has enrolled');
    expect(await idsOf(empty), 'the empty list state has no axe violations').toEqual([]);

    const failed = draw(
      withList(
        { locked: false, idle_minutes: null },
        { outcome: 'failed', value: 'the table is down' },
      ),
    );
    expect(failed, 'the unreadable list refusal drew').toContain(
      'The enrolment list could not be read: the table is down',
    );
    expect(await idsOf(failed), 'the failed list state has no axe violations').toEqual([]);

    const listed = draw(
      withList({ locked: false, idle_minutes: null }, { outcome: 'read', value: [enrolled] }),
    );
    expect(listed, 'the clients card drew its row').toContain('Chrome on macOS (3f2a9c1b)');
    expect(listed, 'the revoke press drew').toContain('revoke vault on Chrome on macOS (3f2a9c1b)');
    expect(await idsOf(listed), 'the clients card has no axe violations').toEqual([]);
  });

  /**
   * The document viewer, as a server render reaches it: the read is in an
   * effect, so this is the state the page opens in - the pending line under
   * its own `<main>` landmark.
   */
  it('draws the document viewer opening, with no violations', async () => {
    const html = render(Document, {
      props: {
        slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
        path: '/proj/docs/plan.md',
        reviewable: false,
        connection: untouched(),
      },
    }).body;
    expect(html).toContain('Opening /proj/docs/plan.md');
    expect(await idsOf(html)).toEqual([]);
  });
});

/**
 * Every strip row's store, seeded (or cleared) as one.
 *
 * The strip reads the module singletons rather than props, and this file
 * shares them with the checks around it, so the clear is as much the fixture
 * as the seed.
 */
function seedStrip(on: boolean): void {
  subagents.sync(
    on
      ? [
          {
            name: 'map the calls',
            dispatch_id: 'tu-sub',
            agent_type: 'general-purpose',
            running: true,
            failed: false,
            backgrounded: false,
            ended_at: null,
            calls: 2,
            tail: [],
            usage: null,
          },
        ]
      : null,
  );
  processes.sync(
    on
      ? {
          processes: [
            { pid: 10, parent_pid: 1, name: 'cargo', command: 'cargo test', memory_bytes: 412 },
          ],
        }
      : null,
    on
      ? [
          {
            task_id: 't-1',
            is_backgrounded: true,
            task_type: 'local_bash',
            description: 'run the gate',
            command: 'cargo test',
            tool_use_id: 'tu-bash',
          },
        ]
      : null,
    false,
    { calls: new Map(), owners: new Map(), stoppedTasks: new Set() },
  );
  connectors.sync(on ? [{ kind: 'gotify', id: 'g-1', key: 'ci', value: 'any priority' }] : null);
  schedules.sync(on ? [{ id: 'c-1', key: 'rules sweep', value: 'in 27d \u{b7} recurring' }] : null);
  mcp.sync(
    on
      ? [
          {
            name: 'forge',
            k: 'forge \u{b7} session',
            v: '2 tools',
            tools: ['roster'],
            command: 'node forge-server.js',
            reason: null,
            synthetic: false,
          },
        ]
      : null,
  );
  git.sync(
    on
      ? {
          label: 'feat/x \u{b7} 3 files',
          head: "the project's tree",
          ahead: null,
          uncommitted: {
            files: [{ path: 'a.rs', added: 1, removed: 0, status: 'modified' as const }],
            totalFiles: 1,
            totalAdded: 1,
            totalRemoved: 0,
          },
          pr: null,
          gate: null,
        }
      : null,
  );
  tasks.sync(
    on
      ? [
          {
            id: 't1',
            status: 'in_progress',
            display: 'doing a task',
            subject: 'a task',
            owner: 'orchestrator',
            meta: 'in progress \u{b7} 2h',
          },
        ]
      : null,
  );
  monitors.sync(
    on
      ? [
          {
            id: 'm1',
            running: true,
            completed: false,
            name: 'ci-watch',
            label: 'persistent',
            command: 'gh run watch 18234567',
          },
        ]
      : null,
  );
  // The files slip is mandatory (the maintainer, 2026-10-17), so a seeded strip draws it.
  files.sync(on ? '/Users/me/proj/.claude/worktrees/probe' : null, on ? 'probe' : null);
}
