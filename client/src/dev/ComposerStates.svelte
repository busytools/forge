<script lang="ts">
  /**
   * The composer, drawn in every state it takes, so the page can be put beside
   * `docs/book/src/ui/client/web-composer.html` without a running forge.
   *
   * The mockup's own order, and the mockup's own words: this is the page the
   * by-width check reads, and a specimen whose copy drifts from the drawing
   * makes the comparison say something the drawing does not.
   *
   * Every state the component can be in is here, including the three that no
   * prop reaches: the in-flight slash command, which comes from text the reader
   * sent (`Driven` types it), and the two one-shot states a take leaves behind.
   *
   * Reached only from the development route, and only through `fixture.ts`'s
   * deferred import, so neither it nor its specimens reach the shipped bundle.
   */
  import { onDestroy, onMount } from 'svelte';

  import Composer from '../composer/Composer.svelte';
  import TakeoverBar from '../composer/TakeoverBar.svelte';
  import Queue from '../chat/Queue.svelte';
  import { pinnedRow } from '../chat/pinnedRow.svelte';
  import { files } from '../chat/files.svelte';
  import { git } from '../chat/git.svelte';
  import { mcp } from '../chat/mcp.svelte';
  import { review } from '../chat/review.svelte';
  import { subagents } from '../chat/subagents.svelte';
  import { tasks } from '../chat/tasks.svelte';
  import type { TurnInfo } from '../chat/units';
  import { subjectKey } from '../protocol';
  import Arising from './Arising.svelte';
  import Driven from './Driven.svelte';
  import type {
    ComposerConnection,
    ComposerProps,
    ComposerRecord,
    SeatRead,
  } from '../composer/view';
  // The Queue specimen's own prop is the socket-shaped one, and the stand-in
  // above is the composer's narrower view of it.
  import type { Connection } from '../socket';
  import type { Dictation, RowPhase } from '../composer/dictate.svelte';
  import type { Take } from '../composer/wire';
  import type { SessionSlot } from '../wire/types';

  const SLOT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };
  /**
   * The one specimen with a running turn, on its own seat: the pin is read per
   * seat, so a shared slot would put the figures on every specimen's row.
   */
  const LIVE_SLOT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'live' };
  /** The bar's mic is the composer's shared control; this fixture only needs
   *  the parts the control reads. */
  const barDictate = {
    take: null,
    held: false,
    panel: false,
    toggle: () => {},
  } as unknown as Dictation;
  const barTake: Take = {
    phase: 'recording',
    levels: [0.2, 0.4, 0.3],
    peakDb: -18,
    progress: { done: 0, total: null },
    elapsedMs: 2400,
    floorDb: -55,
  };
  const running: TurnInfo = {
    running: true,
    failed: false,
    duration_ms: 42_000,
    api_ms: null,
    ended_at_utc: null,
    model: 'claude-opus-5',
    thinking_tokens: 1200,
    input_tokens: 18_400,
    output_tokens: 3100,
    cache_read_tokens: 30_000,
    cache_written_tokens: 4800,
    session_cost_usd: null,
  };

  onMount(() => {
    pinnedRow.set(subjectKey({ session: LIVE_SLOT }), running);
    // **The row's chips are stores, not props.** Seeded once for the page so
    // every specimen draws the bar a real seat draws; the segment components
    // are the same ones, so their own states come with them.
    subagents.sync([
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
    ]);
    files.sync('/Users/me/proj', 'proj');
    mcp.sync([
      {
        name: 'forge',
        k: 'forge \u{b7} session',
        v: '2 tools',
        tools: ['roster'],
        command: 'node forge-server.js',
        reason: null,
        synthetic: false,
      },
    ]);
    git.sync({
      label: 'feat/composer-one-bar \u{b7} 3 files',
      head: "the project's tree",
      ahead: null,
      uncommitted: null,
      pr: null,
      gate: null,
    });
    tasks.sync([
      {
        id: 't-1',
        status: 'in_progress',
        display: 'Rolling the chip',
        subject: 'Roll the chip',
        owner: 'orchestrator',
        meta: '1 of 3',
      },
    ]);
    review.sync(
      [
        {
          id: 'r-1',
          state: 'question',
          where: 'a.rs:1',
          words: 'the answer',
          waiting: true,
          synthetic: false,
        },
      ],
      [],
    );
  });
  onDestroy(() => {
    pinnedRow.set(subjectKey({ session: LIVE_SLOT }), null);
    subagents.sync(null);
    files.sync(null, null);
    mcp.sync(null);
    git.sync(null);
    tasks.sync(null);
    review.sync(null, null);
  });

  /**
   * A connection that sends nothing and records everything.
   *
   * The page is drawn rather than driven, so there is no core to answer - but
   * what a dock ANSWERS with is the thing a by-width check cannot see by
   * looking, so every command lands on `window.__composerSent` where a check
   * can read it back.
   */
  const sent: unknown[] = [];
  const idle = {
    dispatch: (command: unknown) => {
      sent.push(command);
      (globalThis as { __composerSent?: unknown[] }).__composerSent = sent;
      return null;
    },
    onMessage: () => () => {},
    onStatus: () => () => {},
    status: () => 'open',
    store: () => undefined,
    settings: () => null,
    frame: () => true,
  } as unknown as ComposerConnection;

  function blank(): ComposerRecord {
    return {
      slot: { org: 'Busytools', project: 'forge', label: 'orchestrator' },
      composer: { take: null, notice: null, machine: null },
      pending_asks: [],
      header: { turn_in_flight: false },
      slash_commands: [
        { name: '/clear', description: 'Clear chat history' },
        { name: '/help', description: 'Show help' },
      ],
      subagents: [
        { name: 'cli-version', description: 'settled 3m' },
        { name: 'cli-audit', description: 'never run' },
      ],
      file_index: { entries: {} },
      resume_sessions: [],
    };
  }

  function seat(over: Partial<SeatRead> = {}): SeatRead {
    return { lifecycle: 'Running', reason: null, waking: false, pendingDepth: 1, ...over };
  }

  /** A specimen's props with the seat, record and connection every composer needs. */
  function withDefaults(over: Partial<ComposerProps>): ComposerProps {
    return {
      record: over.record ?? blank(),
      slot: over.slot ?? SLOT,
      seat: over.seat ?? seat(),
      refused: over.refused ?? null,
      connection: idle,
      dictation: over.dictation ?? false,
      voice: over.voice ?? false,
      reading: over.reading ?? false,
    };
  }

  /** A take as the wire carries one, which is what a record holds. */
  function take(over: Record<string, unknown> = {}): Record<string, unknown> {
    return {
      phase: 'recording',
      // The mockup's own envelope, so the meter reads as the drawing's does.
      levels: [
        0.12, 0.26, 0.48, 0.72, 0.94, 0.64, 0.4, 0.26, 0.14, 0.1, 0.3, 0.54, 0.78, 0.96, 0.7, 0.46,
        0.28, 0.14, 0.1, 0.22, 0.44, 0.66, 0.5, 0.34, 0.2, 0.12,
      ],
      peak_db: -18,
      progress: [0, null],
      floor_db: -50,
      elapsed_ms: 7000,
      ...over,
    };
  }

  const permission = {
    kind: 'permission',
    request: {
      tool_call: {
        tool_call_id: 'tu-1',
        title: 'Bash',
        kind: 'execute',
        status: 'pending',
        content: [],
        locations: [],
        raw_input: { command: 'git push origin polish/rate-limit-chip-softer-34' },
      },
      display: { title: 'Bash', display_name: null, description: null, decision_reason: null },
      options: [
        { option_id: 'once', name: 'Allow once', kind: 'allow', action: { kind: 'allow' } },
        {
          option_id: 'always',
          name: 'Allow always for Bash · git push *',
          kind: 'allow',
          action: { kind: 'allow' },
        },
        {
          option_id: 'edit',
          name: 'Allow with edits',
          kind: 'edit',
          action: { kind: 'allow_with_input' },
        },
        { option_id: 'deny', name: 'Deny', kind: 'deny', action: { kind: 'deny' } },
        {
          option_id: 'notes',
          name: 'Tell the agent something else',
          kind: 'notes',
          action: { kind: 'deny' },
        },
      ],
    },
  };

  const readOutside = {
    kind: 'permission',
    request: {
      ...permission.request,
      tool_call: {
        ...permission.request.tool_call,
        tool_call_id: 'tu-2',
        title: 'Read',
        raw_input: { file_path: '/tmp/forge-deny-scenario.txt' },
      },
      display: {
        title: 'Read',
        display_name: null,
        decision_reason: 'Path is outside allowed working directories',
        description: 'Reads the contents of a file outside this project.',
      },
      options: permission.request.options.slice(0, 1).concat(permission.request.options.slice(3)),
    },
  };

  /** A root post that tags two people: no thread, so the card says `root message`. */
  const slackDraft = {
    kind: 'slack_draft',
    request: {
      id: 'draft-1',
      workspace: 'Acme',
      conversation_label: '#granite-staging-alerts',
      thread_ts: null,
      text: 'The staging deploy is green, <@U2> and <@U3>. Rolling to production once the 14:30 window closes.',
      operation: 'post',
      thread: null,
      tagged: [
        { id: 'U2', name: 'bob' },
        { id: 'U3', name: 'carol' },
      ],
    },
  };

  /** The chosen shape: a reply whose thread and tags the core named. */
  const slackReply = {
    kind: 'slack_draft',
    request: {
      ...slackDraft.request,
      id: 'draft-2',
      thread_ts: '1790956000.969469',
      text: 'Confirmed - the replica caught the bad statement, so production is clear to take the same set.',
      thread: { author: 'alice', excerpt: 'the staging deploy is green...' },
      tagged: [
        { id: 'U2', name: 'bob' },
        { id: 'U3', name: 'carol' },
      ],
    },
  };

  /** A long excerpt and a long tag list: the measured crowded state. */
  const slackLong = {
    kind: 'slack_draft',
    request: {
      ...slackDraft.request,
      id: 'draft-4',
      conversation_label: '#incident-2026-11-03',
      thread_ts: '1790956000.969469',
      text: 'Holding the promotion until the p99 settles. Next read in an hour.',
      thread: {
        author: 'priya.raman',
        excerpt: 'the canary is holding at 1% and every check is green, but the p99 on the read...',
      },
      tagged: [
        { id: 'U2', name: 'oncall' },
        { id: 'U3', name: 'dmitri' },
        { id: 'U4', name: 'alice' },
        { id: 'U5', name: 'bob' },
        { id: 'U6', name: 'carol' },
        { id: 'U7', name: 'marco' },
        { id: 'U8', name: 'priya' },
      ],
    },
  };

  /** A parent the core could not read, and a tag it could not name. */
  const slackUnresolved = {
    kind: 'slack_draft',
    request: {
      ...slackDraft.request,
      id: 'draft-5',
      thread_ts: '1790956000.969469',
      text: 'Confirmed <@U9>.',
      thread: null,
      tagged: [{ id: 'U9', name: null }],
    },
  };

  /** A held vault call, and its locked twin: the masked fields exist only on
   *  the locked card, and both are states the dock draws. */
  const vaultAsk = {
    kind: 'vault',
    request: {
      id: 'vault-1',
      tool: 'vault__get',
      summary: "read the password for 'bank'",
      item_id: 'cipher-id',
      item_name: 'bank',
      field: 'password',
      masked_diff: null,
      attachment: null,
      needs_unlock: false,
    },
  };

  // Only an existing item's name needs the keys: a locked card draws the id
  // in its place while the field, masked diff and destination stay key-free
  // and drawn. The update's masked diff rides the arguments rather than a read.
  const vaultLocked = {
    kind: 'vault',
    request: {
      ...vaultAsk.request,
      id: 'vault-2',
      tool: 'vault__update',
      summary: "change password on 'cipher-id'",
      item_name: null,
      field: null,
      masked_diff: 'password changed',
      needs_unlock: true,
    },
  };

  // The reported vault batch: three searches, unlocked.
  const vaultBatch = {
    kind: 'vault_batch',
    request: {
      id: 'vault-batch-1',
      summary: '3 vault actions, applied in order',
      actions: [
        { tool: 'vault__search', summary: "search for 'betterstack' (0 hits)" },
        { tool: 'vault__search', summary: "search for 'gmail' (20 hits)" },
        { tool: 'vault__search', summary: "search for 'backup codes' (3 hits)" },
      ],
      needs_unlock: false,
    },
  };

  // A locked batch: key-free rows plus the unlock fields.
  const vaultBatchLocked = {
    kind: 'vault_batch',
    request: {
      id: 'vault-batch-2',
      summary: '3 vault actions, applied in order',
      actions: [
        {
          tool: 'vault__update',
          summary: "change password, notes on 'cipher-bank'",
          item_id: 'cipher-bank',
          masked_diff: 'notes, password changed',
        },
        {
          tool: 'vault__get',
          summary: 'read password for item cipher-notes',
          item_id: 'cipher-notes',
          field: 'password',
          destination: '/tmp/forge-vault-1/a-1',
        },
        {
          tool: 'vault__attachment_put',
          summary: "replace 'att-recovery' on 'cipher-bank' with 'codes.txt'",
          item_id: 'cipher-bank',
          attachment: { name: 'codes.txt', size: 2048, replaces: 'att-recovery' },
        },
      ],
      needs_unlock: true,
    },
  };

  // A mixed batch that shows the neutral and destructive chips together.
  const vaultBatchMixed = {
    kind: 'vault_batch',
    request: {
      id: 'vault-batch-3',
      summary: '3 vault actions, applied in order',
      actions: [
        { tool: 'vault__search', summary: "search for 'bank' (1 hit)" },
        {
          tool: 'vault__update',
          summary: "change name on 'bank'",
          item_id: 'cipher-bank',
          item_name: 'bank',
        },
        {
          tool: 'vault__trash',
          summary: "move 'old forum' to the trash",
          item_id: 'cipher-forum',
          item_name: 'old forum',
        },
      ],
      needs_unlock: false,
    },
  };

  /** A held draft whose verbs are not a post's: one wording for every
   *  operation is the defect the copy exists to avoid. */
  const slackDelete = {
    kind: 'slack_draft',
    request: {
      ...slackDraft.request,
      id: 'draft-3',
      thread_ts: '1790956000.969469',
      text: '[delete] message 1790956000.969469',
      operation: 'delete',
      thread: {
        author: 'alex',
        excerpt: 'the replica caught the bad statement, so production is...',
      },
      tagged: [],
    },
  };

  const questionSingle = {
    kind: 'question',
    request: {
      tool_call: {
        tool_call_id: 'tu-q1',
        title: 'AskUserQuestion',
        kind: 'other',
        status: 'pending',
        content: [],
        locations: [],
        raw_input: {},
      },
      prompt: {
        header: 'Environments',
        question: 'Pick the environment to deploy to.',
        multi_select: false,
        options: [
          {
            option_id: 'staging',
            label: 'Staging',
            description: 'the pre-production cluster',
            preview: '**staging** · deploys run the full migration set against the replica first.',
          },
          {
            option_id: 'prod',
            label: 'Production',
            description:
              'live traffic, and the migration set runs against the replica first so a bad statement is caught before it reaches a customer',
            preview: 'Rolling deploy · **five minutes of 1% traffic** before the rest.',
          },
          {
            option_id: 'dev',
            label: 'Development',
            description: null,
            preview: '```sh\ndeploy --env dev --skip-migrations\n```',
          },
        ],
      },
      question_index: 1,
      total_questions: 3,
    },
  };

  const question = {
    kind: 'question',
    request: {
      tool_call: {
        tool_call_id: 'tu-q',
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
            option_id: 'staging',
            label: 'Staging',
            description: 'the pre-production cluster',
            preview: '**staging** · deploys run the full migration set against the replica first.',
          },
          {
            option_id: 'prod',
            label: 'Production',
            description:
              'live traffic, and the migration set runs against the replica first so a bad statement is caught before it reaches a customer',
            preview: 'Rolling deploy · **five minutes of 1% traffic** before the rest.',
          },
          {
            option_id: 'dev',
            label: 'Development',
            description: null,
            preview: '```sh\ndeploy --env dev --skip-migrations\n```',
          },
        ],
      },
      question_index: 1,
      total_questions: 3,
    },
  };

  const documentHandOff = {
    kind: 'document_hand_off',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000dd',
      path: '/tmp/composer-rethink/brief.md',
      reviewable: true,
      reason: 'read the brief and answer the three open questions',
    },
  };

  const browserHandOff = {
    kind: 'browser_hand_off',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000aa',
      reason: 'confirm the staging deploy page shows the new rate-limit chip',
      tab: 3,
    },
  };

  const settingsWrite = {
    kind: 'settings_write',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000bb',
      edits: [
        {
          key: 'orgs.Busytools.projects.forge.max_threads',
          current: 2,
          proposed: 4,
          unset: false,
        },
      ],
    },
  };

  const settingsBatch = {
    kind: 'settings_write',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000bb',
      edits: [
        { key: 'vault.url', current: null, proposed: 'https://vault.test', unset: false },
        { key: 'vault.email', current: null, proposed: 'me@vault.test', unset: false },
      ],
    },
  };

  const settingsUnset = {
    kind: 'settings_write',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000cc',
      edits: [
        {
          key: 'orgs.Busytools.projects.forge.env_file',
          current: '/tmp/forge.env',
          proposed: null,
          unset: true,
        },
      ],
    },
  };

  const settingsRemoved = {
    kind: 'settings_write',
    request: {
      id: '0192e1c0-0000-7000-8000-0000000000cd',
      edits: [
        {
          key: 'accounts.Qwen4-Local',
          current: {
            display_name: 'Qwen4-Local',
            provider: 'anthropic',
            base_url: 'http://127.0.0.1:4010',
            token: '<masked>',
            models: ['qwen4-35b-a3b'],
          },
          proposed: null,
          unset: true,
          removed: true,
        },
        {
          key: 'orgs.Default.accounts',
          current: ['Stargate', 'Qwen4-Local'],
          proposed: ['Stargate'],
          unset: false,
          removed: false,
        },
      ],
    },
  };

  /**
   * One specimen: what it is called, the composer it draws, and - for a state
   * only the reader can produce - the text to type, the send that follows it,
   * or the press that reaches a folded ask.
   */
  const specimens: {
    label: string;
    props: Partial<ComposerProps>;
    driven?: string;
    send?: boolean;
    click?: string;
    rising?: { draft: string; later: Partial<ComposerProps> };
    /** A specimen the line's own width is judged at: it takes the whole row. */
    wide?: boolean;
    /** A specimen that draws the takeover's bar itself, with no shell to open. */
    bar?: boolean;
    barTakeline?: { tone: string; text: string } | null;
    barPhase?: RowPhase | null;
    barTake?: Take | null;
  }[] = [
    { label: 'idle', props: {} },
    {
      label: 'idle · a live seat',
      props: {
        slot: LIVE_SLOT,
        record: { ...blank(), slot: LIVE_SLOT },
      },
    },
    { label: 'typing · one line', props: {}, driven: 'roll the chip to staging', send: false },
    {
      label: 'typing · wrapped',
      props: {},
      driven:
        'roll the rate-limit chip to staging, but only if the replica caught the bad statement. If it did not, leave production alone and tell me what it saw.',
      send: false,
    },
    { label: 'autocomplete · slash', props: {}, driven: '/', send: false },
    { label: 'autocomplete · files', props: {}, driven: '@composer', send: false },
    { label: 'autocomplete · subagents', props: {}, driven: '&cli', send: false },
    { label: 'autocomplete · emoji', props: {}, driven: ':thu', send: false },
    {
      label: 'autocomplete · resume',
      props: {
        record: {
          ...blank(),
          resume_sessions: [
            { session_id: '0192e1c0-4a7b-7000-8000-000000000001', summary: 'the composer cut' },
            { session_id: '0192e1c0-91fd-7000-8000-000000000002', summary: 'the board sweep' },
          ],
        },
      },
      driven: '/resume 0192',
      send: false,
    },
    {
      label: 'hint · authentication',
      props: {
        seat: seat({ lifecycle: 'AuthRequired' }),
        record: {
          ...blank(),
          composer: { take: null, notice: null, machine: null },
        },
      },
    },
    {
      label: 'recording',
      props: {
        dictation: true,
        record: {
          ...blank(),
          composer: { take: take(), notice: null, machine: null },
        },
      },
    },
    {
      label: 'transcribing',
      props: {
        dictation: true,
        record: {
          ...blank(),
          composer: {
            take: take({ phase: 'transcribing', progress: [2, 6], peak_db: -22 }),
            notice: null,
            machine: null,
          },
        },
      },
    },
    {
      label: 'notice · quiet room',
      props: {
        dictation: true,
        record: {
          ...blank(),
          composer: {
            take: null,
            notice: {
              kind: 'line',
              tone: 'q',
              text: 'nothing above -50 dBFS in 4s · loudest was -38.2 · try again',
            },
            machine: null,
          },
        },
      },
    },
    {
      label: 'notice · what the core refused',
      props: {
        dictation: true,
        record: {
          ...blank(),
          composer: {
            take: null,
            notice: {
              kind: 'line',
              tone: 'bad',
              text: 'microphone is held by another application',
            },
            machine: null,
          },
        },
      },
    },
    {
      label: 'landed · one green beat, then idle',
      props: {
        record: {
          ...blank(),
          composer: {
            take: null,
            notice: { kind: 'landed', text: 'fix the flaky retry test and', truncated: false },
            machine: null,
          },
        },
      },
    },
    {
      label: 'blocking · waking up',
      props: { seat: seat({ lifecycle: 'Spawning' }) },
    },
    {
      label: 'blocking · reading the conversation',
      props: { reading: true },
    },
    {
      label: 'blocking · a slash command in flight (typed, then sent)',
      props: { record: { ...blank(), header: { turn_in_flight: true } } },
      driven: '/compact',
    },
    {
      label: 'blocking · handing the session over',
      props: {
        record: {
          ...blank(),
          composer: { take: null, notice: null, machine: 'handoff' },
        },
      },
    },
    {
      label: 'blocking · compacting',
      props: {
        record: {
          ...blank(),
          composer: { take: null, notice: null, machine: 'compacting' },
        },
      },
    },
    {
      label: 'blocking · error',
      props: {
        seat: seat({ lifecycle: 'Failed', reason: 'the CLI exited with status 1' }),
      },
    },
    {
      label: 'blocking · not running',
      props: {
        seat: seat({ waking: true, reason: 'this seat has no session behind it' }),
      },
    },
    { label: 'dock · permission', props: { record: { ...blank(), pending_asks: [permission] } } },
    {
      label: 'dock · with a take still running behind it',
      props: {
        record: {
          ...blank(),
          pending_asks: [permission],
          composer: { take: take(), notice: null, machine: null },
        },
      },
    },
    {
      label: "dock · with the CLI's own reason",
      props: { record: { ...blank(), pending_asks: [readOutside] } },
    },
    { label: 'dock · slack draft', props: { record: { ...blank(), pending_asks: [slackDraft] } } },
    { label: 'dock · vault call', props: { record: { ...blank(), pending_asks: [vaultAsk] } } },
    {
      label: 'dock · vault unlock',
      props: { record: { ...blank(), pending_asks: [vaultLocked] } },
    },
    { label: 'dock · vault batch', props: { record: { ...blank(), pending_asks: [vaultBatch] } } },
    {
      label: 'dock · vault batch unlock',
      props: { record: { ...blank(), pending_asks: [vaultBatchLocked] } },
    },
    {
      label: 'dock · vault batch, mixed',
      props: { record: { ...blank(), pending_asks: [vaultBatchMixed] } },
    },
    {
      label: 'dock · slack reply',
      props: { record: { ...blank(), pending_asks: [slackReply] } },
      wide: true,
    },
    {
      label: 'dock · slack reply, crowded',
      props: { record: { ...blank(), pending_asks: [slackLong] } },
      wide: true,
    },
    {
      label: 'dock · slack unresolved',
      props: { record: { ...blank(), pending_asks: [slackUnresolved] } },
    },
    {
      label: 'dock · slack delete',
      props: { record: { ...blank(), pending_asks: [slackDelete] } },
    },
    {
      label: 'dock · slack send-back, open',
      props: { record: { ...blank(), pending_asks: [slackDraft] } },
      // The second verb is the send-back's own door; the first is Post.
      click: '.dock .acts .btn:nth-child(2)',
    },
    {
      label: 'dock · vault send-back, open',
      props: { dictation: true, record: { ...blank(), pending_asks: [vaultAsk] } },
      // The second verb is the send-back's own door; the first is Approve.
      click: '.dock .acts .btn:nth-child(2)',
    },
    {
      label: 'dock · question · one answer',
      props: { record: { ...blank(), pending_asks: [questionSingle] } },
    },
    {
      label: 'dock · question · several answers',
      props: { record: { ...blank(), pending_asks: [question] } },
    },
    {
      label: 'dock · question · folded',
      props: { record: { ...blank(), pending_asks: [question] } },
      click: '.dock .chevb',
    },
    {
      label: 'dock · permission · folded',
      props: { record: { ...blank(), pending_asks: [permission] } },
      click: '.dock .chevb',
    },
    {
      label: 'dock · slack draft · folded',
      props: { record: { ...blank(), pending_asks: [slackDraft] } },
      click: '.dock .chevb',
    },
    {
      label: 'dock · document hand-off',
      props: { record: { ...blank(), pending_asks: [documentHandOff] } },
    },
    {
      label: 'dock · document hand-off · folded',
      props: { record: { ...blank(), pending_asks: [documentHandOff] } },
      click: '.dock .chevb',
    },
    {
      label: 'dock · held config write',
      props: { record: { ...blank(), pending_asks: [settingsWrite] } },
    },
    {
      label: 'dock · held config write · one batch',
      props: { record: { ...blank(), pending_asks: [settingsBatch] } },
    },
    {
      label: 'dock · held config write · clearing a key',
      props: { record: { ...blank(), pending_asks: [settingsUnset] } },
    },
    {
      label: 'dock · held config write · removing an account',
      props: { record: { ...blank(), pending_asks: [settingsRemoved] } },
    },
    {
      label: 'dock · browser hand-off',
      props: { record: { ...blank(), pending_asks: [browserHandOff] } },
    },
    {
      label: 'dock · browser hand-off · folded',
      props: { record: { ...blank(), pending_asks: [browserHandOff] } },
      click: '.dock .chevb',
    },
    {
      label: 'takeover · browser hand-off',
      props: {},
      bar: true,
    },
    {
      label: 'takeover · browser hand-off · a refused take',
      props: {},
      bar: true,
      barTakeline: { tone: 'bad', text: 'the microphone did not open' },
    },
    {
      label: 'takeover · browser hand-off · a running take',
      props: {},
      bar: true,
      barPhase: 'recording',
      barTake,
    },
    {
      label: 'dock · the draft chip under a parked question',
      props: {},
      rising: {
        draft: 'actually, roll staging first and tell me what the replica saw',
        later: { record: { ...blank(), pending_asks: [question] } },
      },
    },
    {
      label: 'dock · queued behind another',
      props: {
        seat: seat({ pendingDepth: 3 }),
        record: { ...blank(), pending_asks: [permission] },
      },
    },
  ];

  /**
   * The prompts waiting in the CLI's queue, in the pile's own specimen.
   *
   * **The words fill their line or the card is broken**: this is what a
   * real-engine measurement and the eye read for #1705, and the mockup's own
   * copy is kept so the two can be set side by side.
   */
  const pile = [
    { uuid: 'q1', source: 'you', text: 'fix the flaky retry test before the gate' },
    { uuid: 'q2', source: 'cron', text: 'nightly sweep: re-run the bench suite' },
  ];
</script>

<div class="states">
  {#each specimens as specimen (specimen.label)}
    <section class:wide={specimen.wide}>
      <h3>{specimen.label}</h3>
      {#if specimen.driven !== undefined}
        <Driven
          command={specimen.driven}
          send={specimen.send ?? true}
          click={specimen.click ?? null}
          props={withDefaults(specimen.props)}
        />
      {:else if specimen.rising !== undefined}
        <Arising
          initial={withDefaults(specimen.props)}
          draft={specimen.rising.draft}
          later={withDefaults(specimen.rising.later)}
        />
      {:else if specimen.click !== undefined}
        <Driven click={specimen.click} props={withDefaults(specimen.props)} />
      {:else if specimen.bar === true}
        <div class="comp">
          <TakeoverBar
            title="browser hand-off · tab 3"
            reason="confirm the staging deploy page shows the new rate-limit chip"
            notes="the staging chip is missing"
            onback={() => {}}
            ondone={() => {}}
            onnotnow={() => {}}
            onfeedback={() => {}}
            dictate={barDictate}
            dictation={true}
            takeline={specimen.barTakeline ?? null}
            phase={specimen.barPhase ?? null}
            take={specimen.barTake ?? null}
          />
        </div>
      {:else}
        <div class="comp">
          <Composer {...withDefaults(specimen.props)} />
        </div>
      {/if}
    </section>
  {/each}
  <section>
    <h3>queue · two waiting, the newest in front</h3>
    <div class="comp">
      <div class="composer">
        <Queue rows={pile} ended={null} slot={SLOT} connection={idle as unknown as Connection} />
      </div>
    </div>
  </section>
</div>

<style>
  /* The specimen page's own framing, which is not the client's theme: the
     composer's slot in a real page is the session column's foot, and what is
     being looked at here is the box, not the page around it. */
  /* The specimens whose whole point is the line's width take the full row,
     judged at the mock's own 1258 rather than at whatever the window is. */
  .states section.wide {
    grid-column: 1 / -1;
    max-width: 1258px;
  }
  .states {
    display: grid;
    /* `min()` so a phone gets one column the width of the screen rather than a
       420px cell the page scrolls sideways to reach: the composer is the thing
       being measured at that width, not this grid. */
    grid-template-columns: repeat(auto-fill, minmax(min(100%, 420px), 1fr));
    gap: 22px;
    padding: 26px 30px 60px;
  }

  h3 {
    color: var(--dim);
    font-family: var(--mono);
    font-size: var(--fs-label);
    letter-spacing: 0.06em;
    margin-bottom: 6px;
    text-transform: uppercase;
  }

  section {
    min-width: 0;
  }
</style>
