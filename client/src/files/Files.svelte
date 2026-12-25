<script lang="ts">
  /**
   * The files page: one seat's whole working tree, walked file by file, with
   * comments droppable on any line or rendered markdown block, and the
   * dropped set listed beside the reader.
   *
   * It subscribes the seat itself, as the review page does, and answers
   * nothing. **The tree follows the SEAT** - a thread's own worktree, the
   * orchestrator's checkout - so the page is keyed to the slot and never to a
   * branch
   * the tree happens to be on.
   *
   * **The writes are the review page's own** (`review/write.ts`): a comment
   * is an `upsert_review_thread` under the seat's TREE scope, a reply the
   * same with the reviewer's turn appended, a resolve a
   * `set_review_thread_status`, and `finish review` a `submit_review` that
   * seals the sitting into one round and nudges the seat with `Review #N
   * ready`. Every write announces `reviews_changed`, so the record's review
   * fields arrive as a patch and the page never re-reads for its own write.
   *
   * **Every box dictates** (the maintainer, 2026-10-17: dictation in a text box is a
   * hard rule): the comment, the reply and the finish summary wear the mic
   * through the composer's own `WordsBox`, over this page's take - the same
   * arrangement the review page has, ported whole so the two pages' boxes
   * behave alike. **The tree filter is the fourth dictated box**, and the
   * page's one raw input: it draws the shared `DictateControl` and `TakeCard`
   * directly over its own `filterBox` state, with no `WordsBox` and no
   * settings panel.
   *
   * Its states are drawn here: nothing yet (reading), a seat the server
   * refused, and a tree with no files.
   */
  import { SvelteSet } from 'svelte/reactivity';
  import { mount, unmount, tick } from 'svelte';

  import FileTree from '../components/FileTree.svelte';
  import type { TreeRow } from '../components/tree';
  import { boxKey } from '../composer/box.svelte';
  import DictateControl from '../composer/DictateControl.svelte';
  import TakeCard from '../composer/TakeCard.svelte';
  import {
    bindPushToTalk,
    Dictation,
    OPEN_DRAWN_MS,
    openCapture,
    takeCounts,
    takePhase,
    takeSilenceLine,
    type RowPhase,
    type TakeLine,
  } from '../composer/dictate.svelte';
  import { axesFor, deviceFor, rememberAxes, rememberDevice } from '../composer/dictation';
  import { Landing } from '../composer/landing';
  import { joined, noticeLine } from '../composer/view';
  import { composerFrom, filesFrom, filesOnly } from '../composer/wire';
  import type { DocRow } from '../doc/comments';
  import { withoutPromptState } from '../platform/prompt-state';
  import { hrefForSlot } from '../routes';
  import type { CommentBox, ReplyBox, TurnEditor, Voice, Words } from '../review/boxes';
  import Conversation from '../review/Conversation.svelte';
  import { awaitsReviewer, latestRound, roundHasWork, roundsNewestFirst } from '../review/view';
  import Tabs from '../review/Tabs.svelte';
  import WordsBox from '../review/WordsBox.svelte';
  import {
    deleteCommand,
    finishRound,
    newThread,
    reopenThread,
    statusCommand,
    upsertCommand,
    withEditedTurn,
    withReply,
    type Sends,
    type SendOutcome,
  } from '../review/write';
  import { watchSession, type SessionRead } from '../session/live';
  import type { ReviewThreadRecord, SessionRecord } from '../session/wire';
  import { DEFAULT_AXES, type DictateAxes } from '../session/wire';
  import type { Connection } from '../socket';
  import type { SessionSlot } from '../wire/types';
  import Inline from './Inline.svelte';
  import Rail from './Rail.svelte';
  import Reader from './Reader.svelte';
  import { contextForComment, railRows, threadsOnPath, treeScope, type RailRow } from './comments';
  import { fileIcon, folderIcon, rootIcon } from './icons';
  import type { ReaderBlock, ReaderHandle } from './reader';
  import {
    foldsFor,
    indexTreeRows,
    matchedEntries,
    NO_MANUAL_FOLDS,
    openedForJump,
    withFold,
  } from './tree';

  let {
    connection,
    slot,
    dictation,
  }: {
    connection: Connection;
    slot: SessionSlot;
    /** Whether this install can dictate at all, which gates every mic. */
    dictation: boolean;
  } = $props();

  let read = $state<SessionRead>({ wire: null, refused: null, review: false });

  $effect(() => {
    return watchSession(connection, slot, false).subscribe(($next) => {
      read = $next;
    });
  });

  const record: SessionRecord | null = $derived(read.wire);
  /** The seat's files, directories dropped: the walk lists both, and the
   *  tree derives its own directories. */
  const entries = $derived(record === null ? [] : filesOnly(filesFrom(record.file_index)));
  /** The tree's own root row: the project's name and the seat's tree. */
  const projectRow = $derived(
    record === null
      ? null
      : { name: slot.project, path: record.state.scan_cwd, icon: rootIcon(record.state.scan_cwd) },
  );

  /** The tree filter's box, the page's fourth dictated box: its draft is the
   *  query the tree narrows by. */
  const filterBox = $state<Words>({
    draft: '',
    busy: false,
    line: null,
    phase: null,
    silent: null,
    panel: false,
    take: null,
    wire: null,
  });
  const query = $derived(filterBox.draft);
  /** The filter input, so a landing puts the caret back in it. */
  let filterEl = $state<HTMLElement | null>(null);

  /** The box's element: the filter is the page's one raw input, not a WordsBox. */
  function elementOf(at: BoxName): HTMLElement | null {
    return at === 'filter' ? filterEl : elements[at];
  }
  /** The folds the reader set themselves: true shut, false open. A folder
   *  absent here follows the page's defaults. */
  let folded = $state<ReadonlyMap<string, boolean>>(NO_MANUAL_FOLDS);
  /** The file the reader shows, which the tree marks as current. */
  let open = $state<string | null>(null);
  /** The live reader, so the rail's jump-backs can reach its lines. */
  let reader = $state<ReaderHandle | null>(null);
  /** A jump's line, applied once the reader for its file is in hand. */
  let pendingLine = $state<number | null>(null);
  /** The resolved threads the reader opened back up - held on the PAGE,
   *  because the reader re-mounts a card whenever a write moves its block
   *  key (the orchestrator's gate, 2026-10-17). */
  const openedResolved = new SvelteSet<string>();

  /** The seat-tree half of the record: the files page's threads and rounds. */
  const treeThreads = $derived(
    record?.tree_reviews.threads.outcome === 'read' ? record.tree_reviews.threads.value : [],
  );
  const treeRounds = $derived(
    record?.tree_reviews.reviews.outcome === 'read'
      ? roundsNewestFirst(record.tree_reviews.reviews.value)
      : [],
  );
  const rows = $derived(railRows(treeThreads));
  /** Review threads the seat has answered and nobody read yet - the header
   *  count. */
  const repliesToRead = $derived(treeThreads.filter(awaitsReviewer).length);

  /**
   * The four boxes, held on the page as the review page holds its own: a
   * take's words and its own line have to reach the box that began the take,
   * and the reader is re-mounted under its boxes.
   */
  type BoxName = 'comment' | 'reply' | 'summary' | 'filter';
  const comment = $state<CommentBox>({
    spot: null,
    draft: '',
    busy: false,
    line: null,
    phase: null,
    silent: null,
    panel: false,
    take: null,
    wire: null,
  });
  const reply = $state<ReplyBox>({
    thread: null,
    index: null,
    draft: '',
    busy: false,
    line: null,
    phase: null,
    silent: null,
    panel: false,
    take: null,
    wire: null,
  });
  const summary = $state<Words>({
    draft: '',
    busy: false,
    line: null,
    phase: null,
    silent: null,
    panel: false,
    take: null,
    wire: null,
  });

  /** Where a take's words belong: the box whose mic began it, stamped at the
   *  press - and the spot/thread it held then, so a box that has MOVED is no
   *  longer the box the take belongs to. */
  let takeIn = $state<BoxName | null>(null);
  let takeSpot = $state<CommentBox['spot']>(null);
  let takeThread = $state<string | null>(null);
  /** The turn a reply slot was EDITING when its take began, so a box that
   *  moved to another turn is no longer the box the take belongs to. */
  let takeIndex = $state<number | null>(null);
  /** Where the last mic was pressed: the box a refusal is owed to. */
  let pressedIn = $state<BoxName | null>(null);
  /** Where a page line about a take is drawn: the box the attempt was made in. */
  let lineIn = $state<BoxName | null>(null);
  /** Which box's mic opened the settings, which is the box that anchors the panel. */
  let panelIn = $state<BoxName | null>(null);
  let dictateLine = $state<TakeLine | null>(null);
  /** The page's own name: the take carries it and the memory reads it, one
   *  literal so the two ends cannot disagree. */
  const surface = 'files' as const;
  const landing = new Landing(surface);
  const elements: Record<Exclude<BoxName, 'filter'>, HTMLElement | null> = {
    comment: null,
    reply: null,
    summary: null,
  };

  const defaults = $derived(connection.settings()?.dictate ?? DEFAULT_AXES);
  let axesEdit = $state<DictateAxes | null>(null);
  let deviceEdit = $state<string | null>(null);
  const key = $derived(boxKey(slot));
  const seatAxes = $derived(axesEdit ?? axesFor(key, defaults));
  const seatDevice = $derived(deviceEdit ?? deviceFor(key));

  function setAxes(next: DictateAxes): void {
    axesEdit = next;
    rememberAxes(key, next);
  }

  function setDevice(next: string | null): void {
    deviceEdit = next;
    rememberDevice(key, next);
  }

  const composer = $derived(composerFrom(record?.composer));

  const dictate = new Dictation({
    connection: () => connection,
    seat: () => slot,
    surface,
    shown: () => composer.take !== null,
    options: () => axesFor(boxKey(slot), defaults),
    device: () => deviceFor(boxKey(slot)),
    capture: openCapture,
    onStart: () => {
      takeIn = pressedIn;
      lineIn = pressedIn;
      takeSpot = comment.spot;
      takeThread = reply.thread;
      takeIndex = reply.index;
      dictateLine = null;
      landing.arm(boxKey(slot), composer.notice);
    },
    // A capture the socket drops takes its arm with it: no notice will spend
    // it, and the stored proof is the reload path.
    onDropped: () => landing.drop(),
    onLine: (line) => {
      lineIn = takeIn;
      dictateLine = line;
      landing.drop();
    },
    onRefused: (line) => {
      lineIn = pressedIn;
      dictateLine = line;
    },
  });

  /**
   * Abandon a live take without submitting it.
   *
   * **The arm goes with it**: a cancel still ends the take at the core - a
   * `dictate_ended` with no words - so nothing lands for it, and an arm left
   * standing would ride whatever notice arrives next. Every card's way out on
   * this page reaches this, including the boxes the reader and the
   * conversation mount over the page's voice.
   */
  function cancelTake(): void {
    landing.drop();
    dictate.act('cancel');
  }

  const rowPhase = $derived(takePhase(dictate, composer.take, slot));
  const rowWire = $derived(takeCounts(dictate, slot));
  /** What the row says when the device is feeding this page's capture nothing. */
  const rowSilent = $derived(takeSilenceLine(dictate, slot)?.text ?? null);

  /** Whether the open has outlasted `OPEN_DRAWN_MS` - the composer's own
   *  `openingShown`: false for the first 180ms and never true for an open
   *  that lands inside it, so a quick press flashes nothing. */
  let openingShown = $state(false);
  $effect(() => {
    if (!dictate.opening) {
      openingShown = false;
      return;
    }
    const at = setTimeout(() => {
      openingShown = true;
    }, OPEN_DRAWN_MS);
    return () => {
      clearTimeout(at);
    };
  });

  /** Whether the narrow tree sheet is up, which covers the reader's boxes. */
  function narrowSheetUp(): boolean {
    return (
      tab === 'files' &&
      sheet === 'tree' &&
      typeof window.matchMedia === 'function' &&
      window.matchMedia('(max-width: 980px)').matches
    );
  }

  /** Whether the filter box is the box the reader sees: the tree column on a
   *  wide page, the tree sheet when the page is narrow. */
  function filterBoxShown(): boolean {
    if (tab !== 'files') return false;
    if (sheet === 'tree') return true;
    return (
      typeof window.matchMedia === 'function' && !window.matchMedia('(max-width: 980px)').matches
    );
  }

  /**
   * The box a key-begun take belongs to: the one the reader's caret is in,
   * else the one drawing, else the summary - whose box is always in the
   * rail. The review page's own rule, so the hold behaves the same on both.
   *
   * **The rail's box counts only while the rail is up**: it is the third
   * column when the width allows, and a sheet that must be raised when it
   * does not - a take whose words landed in a box behind a closed sheet
   * would be a take the reader loses.
   */
  function pttBox(): BoxName | null {
    // **The narrow tree sheet covers the reader**: while it is up the filter
    // is the box the key can begin in, whatever box sits open behind it or
    // holds the caret - the sheet's row is the visible one.
    if (narrowSheetUp() && record !== null && entries.length > 0) return 'filter';
    const active = document.activeElement;
    if (active !== null && active !== document.body) {
      for (const at of ['comment', 'reply', 'summary', 'filter'] as const) {
        if (elementOf(at) === active) return at;
      }
    }
    // The reader's boxes count only while the reader is the half that is up.
    if (tab === 'files') {
      if (comment.spot !== null) return 'comment';
      if (reply.thread !== null) return 'reply';
    }
    // A take in flight keeps its box, so the key's release can end it; a
    // landed take's last box is no longer the target.
    if (takeIn !== null && (rowPhase !== null || dictate.opening)) return takeIn;
    // The summary is the rail's box, and the rail is the files half's.
    if (tab !== 'files') return null;
    if (record === null || entries.length === 0) return null;
    if (sheet === 'tree') return 'filter';
    const railUp = sheet === 'comments' || !window.matchMedia('(max-width: 980px)').matches;
    return railUp ? 'summary' : null;
  }

  // The push-to-talk key, once for the page: a hold begins a take in the box
  // it belongs to, exactly as the composer's own box does.
  bindPushToTalk({
    dictate: () => dictate,
    offered: () => dictation && pttBox() !== null,
    bind: () => composer.bind,
    mode: () => composer.mode,
    // `offered` already asks for a drawn box, so a take can never land in a
    // hidden one here.
    machine: () => false,
    barLine: () => false,
    onBegin: () => {
      const at = pttBox();
      if (at === null) return;
      pressedIn = at;
      elementOf(at)?.focus();
    },
  });

  /** One stable object whose fields are getters: a mounted box reads its
   *  props once, and the panel must never show a frozen axes snapshot. **The
   *  page's own take-abandon rides with it too**, so a box a child component
   *  mounts and passes only the voice through (the reply under a thread, the
   *  edit box) drops the page's landing arm before its cancel. */
  const voice: Voice & { onabandon: () => void } = {
    dictate,
    get offered() {
      return dictation;
    },
    get connection() {
      return connection;
    },
    get bind() {
      return composer.bind;
    },
    get mode() {
      return composer.mode;
    },
    get axes() {
      return seatAxes;
    },
    get device() {
      return seatDevice;
    },
    get defaults() {
      return defaults;
    },
    onaxes: setAxes,
    ondevice: setDevice,
    onabandon: cancelTake,
  };

  /**
   * The edit box every turn card draws off: the page's reply slot when it
   * EDITS a turn (`index` set), which is what lets an edit wear the same
   * mic, take and panel as every other box.
   */
  const editor: TurnEditor = {
    box: reply,
    voice,
    begin: (threadId, index, text) => {
      reply.thread = threadId;
      reply.index = index;
      reply.draft = text;
    },
    send: (threadId, index, text) => {
      const thread = treeThreads.find((held) => held.id === threadId);
      if (thread === undefined) return;
      void editedTurn(thread, index, text);
    },
    cancel: () => {
      reply.thread = null;
      reply.index = null;
      reply.draft = '';
    },
    press: () => (pressedIn = 'reply'),
    hold: () => (panelIn = 'reply'),
    field: (el) => {
      elements.reply = el;
    },
  };

  /** One box's own take row, or `null` when the take is another box's. */
  function phaseIn(at: BoxName): RowPhase | null {
    return takeIn === at ? rowPhase : null;
  }

  /** What each box draws: its own take row, or the box the reader pressed
   *  while its capture is still opening past `OPEN_DRAWN_MS` - a slow
   *  permission round trip says the press landed before the take exists. */
  function phaseFor(at: BoxName): RowPhase | null {
    return phaseIn(at) ?? (openingShown && dictate.opening && takeIn === at ? 'ready' : null);
  }

  /** What each box reads off the page's state: the write in flight, the
   *  record's take and this page's counts, and the two per-box readings. */
  $effect(() => {
    for (const at of ['comment', 'reply', 'summary'] as const) {
      const held = at === 'comment' ? comment : at === 'reply' ? reply : summary;
      const mine = phaseFor(at);
      held.busy = busy;
      held.take = composer.take;
      held.wire = rowWire;
      held.phase = mine;
      // The sentence follows the phase's own rule: a take begun at one mic
      // says the capture is silent THERE, not at the box beside it.
      held.silent = mine === null ? null : rowSilent;
      held.panel = dictate.panel && panelIn === at;
    }
    const filterPhase = phaseFor('filter');
    filterBox.busy = busy;
    filterBox.take = composer.take;
    filterBox.wire = rowWire;
    filterBox.phase = filterPhase;
    filterBox.silent = filterPhase === null ? null : rowSilent;
  });

  /** A take goes with its box: the box that began a LIVE take going - the
   *  reader's cancel, a move to another spot or thread - ends the take. Only
   *  a live take; one already submitted carries its words to the landing.
   *  The summary's box is always on the page, so its takes never go with it. */
  $effect(() => {
    if (takeIn === null) return;
    const gone =
      takeIn === 'summary'
        ? false
        : takeIn === 'comment'
          ? comment.spot === null ||
            takeSpot === null ||
            comment.spot.path !== takeSpot.path ||
            comment.spot.line !== takeSpot.line
          : takeIn === 'reply'
            ? reply.thread === null || reply.thread !== takeThread || reply.index !== takeIndex
            : tab !== 'files';
    const live = dictate.take;
    if (gone && (dictate.opening || (live !== null && !live.submitted))) {
      cancelTake();
    }
  });

  /**
   * A landed take puts its words in the box that began it, once.
   *
   * **A carried notice is the record re-handing words to a box this page no
   * longer holds** - the page that began the take is gone, so the spot, the
   * thread or the turn they came from cannot be named. They are dropped, the
   * same rule a closed box gets, rather than guessed into another box. A
   * notice that names no surface is an older server and keeps its old road
   * to the composer.
   */
  $effect(() => {
    // **Whether this page's own take produced the words**, read before
    // placing: the placement spends the arm, and the guard below is about a
    // record re-hand this page has no claim on (#3193 review).
    const armedHere = landing.armed;
    const words = landing.place(boxKey(slot), composer.notice, composer.take?.generation ?? null);
    if (words === null) return;
    if (
      !armedHere &&
      composer.take === null &&
      composer.notice?.kind === 'landed' &&
      composer.notice.carried === true
    ) {
      return;
    }
    landing.placed(composer.notice);
    if (takeIn === null) return;
    if (takeIn === 'comment') {
      if (
        comment.spot === null ||
        takeSpot === null ||
        comment.spot.path !== takeSpot.path ||
        comment.spot.line !== takeSpot.line
      ) {
        comment.spot = takeSpot;
      }
      if (comment.spot === null) return;
      comment.draft = joined(comment.draft, words);
    } else if (takeIn === 'reply') {
      if (reply.thread === null || reply.thread !== takeThread) reply.thread = takeThread;
      if (reply.thread === null) return;
      reply.draft = joined(reply.draft, words);
    } else if (takeIn === 'filter') {
      filterBox.draft = joined(filterBox.draft, words);
    } else {
      summary.draft = joined(summary.draft, words);
    }
    // **The caret waits for the DOM commit**: the branch swap that brings a
    // box's field back commits after the state writes above, so focusing here
    // would reach an element not yet in the document.
    const at = takeIn;
    void tick().then(() => {
      elementOf(at)?.focus();
    });
  });

  /** Whether a filter take card was drawn on the previous flush, so the caret
   *  returns only when the card LEAVES - not on a page that never showed one. */
  let filterCardShown = false;
  /** Whether the filter take is ending because its BOX is going (the tree
   *  sheet closing or handing over, the page turning narrow): the box moves
   *  nothing, and the sheet is still `'tree'` in the flush the cancel lands
   *  in, so the effect needs the flag rather than the state. */
  let filterGoneWithBox = false;

  /**
   * **The filter input takes the caret when the take card leaves without a
   * landing** - the card's x, or an Escape that abandoned a take - because
   * the next key would otherwise go to the body and the tree's own keyboard.
   * The landing path already puts the caret there; a card the BOX going takes
   * (a tab switch, a sheet close) moves nothing, because the box is gone.
   */
  $effect(() => {
    const phase = filterBox.phase;
    const had = filterCardShown;
    filterCardShown = phase !== null;
    if (phase !== null) {
      filterGoneWithBox = false;
      return;
    }
    if (!had) return;
    const withBox = filterGoneWithBox;
    filterGoneWithBox = false;
    if (withBox || !filterBoxShown()) return;
    void tick().then(() => {
      // The box may have gone while the tick waited for the DOM commit.
      if (!filterBoxShown()) return;
      filterEl?.focus();
    });
  });

  /** The line a take owes, in the box it belongs to. */
  $effect(() => {
    const line = dictateLine ?? noticeLine(composer.notice, landing.holds(composer.notice));
    const at = dictateLine !== null ? lineIn : (takeIn ?? 'comment');
    comment.line = at === 'comment' ? line : null;
    reply.line = at === 'reply' ? line : null;
    summary.line = at === 'summary' ? line : null;
    filterBox.line = at === 'filter' ? line : null;
  });

  /**
   * What `finish review` seals: every thread carrying an unfiled USER turn,
   * read off the record rather than off a set of ids this sitting happened
   * to write. The page-local set said "(1) ready" while the button stayed
   * disabled after a reload took the memory with it (measured live, the maintainer
   * 2026-10-17); the record always knows what is unsealed.
   */
  const unsealed = $derived(
    treeThreads.filter((thread) =>
      thread.comments.some((turn) => turn.author.kind === 'user' && turn.review_id === null),
    ),
  );
  let busy = $state(false);
  let refusal = $state<string | null>(null);
  let now = $state(Date.now());

  /**
   * Which half of the page is up: the tree and the reader, or the
   * conversation - the seat-tree scope's rounds, newest first (the maintainer,
   * 2026-10-17: "just like how the git diff"). Defaults to the files, which
   * is what the page is for; the rail stays drawn on both.
   */
  let tab = $state<'files' | 'conversation'>('files');

  /** The threads carrying a turn nobody filed, for the conversation's rows. */
  const draftIds = $derived(new Set(unsealed.map((thread) => thread.id)));

  /** Whether both tree_reviews halves landed - what the empty copy waits for. */
  const treeRead = $derived(
    record !== null &&
      record.tree_reviews.threads.outcome === 'read' &&
      record.tree_reviews.reviews.outcome === 'read',
  );

  /**
   * Which side panel a narrow screen has raised, or null. The tree and the
   * comments are columns when the width is there and sheets when it is not,
   * and every raising takes a history entry so Android's Back closes what
   * it opened (the board's drawer is the pattern).
   */
  let sheet = $state<'tree' | 'comments' | null>(null);
  const SHEET_ENTRY = 'forgeFilesSheet';

  function heldState(): Record<string, unknown> {
    const held: unknown = history.state;
    return typeof held === 'object' && held !== null ? (held as Record<string, unknown>) : {};
  }

  function openSheet(which: 'tree' | 'comments'): void {
    // The tree sheet is the filter's box: handing it over to another sheet
    // takes a live filter take with it, as closing it does.
    if (sheet === 'tree' && which !== 'tree') abandonFilterTake();
    if (sheet === null) {
      history.pushState(
        { ...withoutPromptState(heldState()), [SHEET_ENTRY]: true },
        '',
        location.href,
      );
    }
    sheet = which;
  }

  /** The tree sheet is the filter's box: closing it takes a live take with it. */
  function abandonFilterTake(): void {
    if (takeIn !== 'filter') return;
    const live = dictate.take;
    if (dictate.opening || (live !== null && !live.submitted)) {
      filterGoneWithBox = true;
      cancelTake();
    }
  }

  /** Close it; the entry on top is stepped back through, one close path. */
  function closeSheet(): void {
    if (sheet === 'tree') abandonFilterTake();
    if (heldState()[SHEET_ENTRY] === true) {
      history.back();
      return;
    }
    sheet = null;
  }

  // **A narrow page hides the tree column**, so a resize that turns narrow
  // under a live filter take is the box going: the take goes with it, the
  // same rule closing the tree sheet keeps.
  $effect(() => {
    if (typeof window.matchMedia !== 'function') return;
    const media = window.matchMedia('(max-width: 980px)');
    const changed = (event: { matches: boolean }): void => {
      if (event.matches && tab === 'files' && sheet !== 'tree') abandonFilterTake();
    };
    media.addEventListener?.('change', changed);
    return () => media.removeEventListener?.('change', changed);
  });

  $effect(() => {
    const restore = () => {
      // The history Back door closes the tree sheet without closeSheet: a live
      // filter take goes with its box here too.
      if (sheet === 'tree') abandonFilterTake();
      if (sheet !== null) sheet = null;
    };
    addEventListener('popstate', restore);
    return () => removeEventListener('popstate', restore);
  });

  $effect(() => {
    if (sheet === null) return;
    const onkey = (event: KeyboardEvent) => {
      if (event.key === 'Escape') closeSheet();
    };
    addEventListener('keydown', onkey);
    return () => removeEventListener('keydown', onkey);
  });

  /**
   * The tree's keyboard (the maintainer, 2026-10-17): the arrows walk the rows WITHOUT
   * a prior focus - pressing one from anywhere on the page marks the row it
   * lands on (the tree's own mark, never the browser's ring) and moving
   * onto a file opens it. Home and End go to the ends, left and right fold
   * a directory, Enter opens or folds. The code pane and any text box keep
   * their own arrows.
   */
  let keyRow = $state<string | null>(null);

  $effect(() => {
    const typingSomewhere = (target: EventTarget | null): boolean =>
      target instanceof HTMLElement &&
      // The rendered markdown is a reading surface too: its blocks take the
      // keyboard, so the tree's arrows must not walk under them.
      (target.closest('.cm-editor') !== null ||
        target.closest('.files-markdown') !== null ||
        target instanceof HTMLInputElement ||
        target instanceof HTMLTextAreaElement ||
        target.isContentEditable);
    const land = (row: TreeRow<unknown> | undefined): void => {
      if (row === undefined) return;
      keyRow = row.path;
      if (row.kind === 'file') open = row.path;
    };
    const step = (delta: number): void => {
      const paths = tree.map((row) => row.path);
      if (paths.length === 0) return;
      const from = keyRow === null ? paths.indexOf(open ?? '') : paths.indexOf(keyRow);
      const at = Math.min(Math.max((from === -1 ? -1 : from) + delta, 0), paths.length - 1);
      land(tree[at]);
    };
    const onkey = (event: KeyboardEvent): void => {
      if (tab !== 'files') return;
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      if (typingSomewhere(event.target)) return;
      switch (event.key) {
        case 'ArrowDown':
          event.preventDefault();
          step(1);
          break;
        case 'ArrowUp':
          event.preventDefault();
          step(-1);
          break;
        case 'Home':
          event.preventDefault();
          land(tree[0]);
          break;
        case 'End':
          event.preventDefault();
          land(tree.at(-1));
          break;
        case 'ArrowLeft':
        case 'ArrowRight': {
          const row = tree.find((held) => held.path === keyRow);
          // A filter's folder rows draw no disclosure, so a fold key has
          // nothing to act on and takes nothing from the browser.
          if (row?.kind !== 'dir' || query.trim() !== '') return;
          event.preventDefault();
          const isClosed = closed.has(row.path);
          if (
            (event.key === 'ArrowRight' && isClosed) ||
            (event.key === 'ArrowLeft' && !isClosed)
          ) {
            fold(row.path);
          }
          break;
        }
        case 'Enter': {
          const row = tree.find((held) => held.path === keyRow);
          if (row === undefined) return;
          if (row.kind === 'dir' && query.trim() !== '') return;
          event.preventDefault();
          if (row.kind === 'dir') fold(row.path);
          else open = row.path;
          break;
        }
        default:
          break;
      }
    };
    addEventListener('keydown', onkey);
    return () => removeEventListener('keydown', onkey);
  });

  // A row the Tab key lands on becomes the keyboard's row, so the mark
  // follows real focus too.
  $effect(() => {
    const onfocus = (event: FocusEvent): void => {
      const target = event.target;
      if (!(target instanceof HTMLElement)) return;
      const row = target.closest('button.rv-dir, button.rv-frow');
      if (row instanceof HTMLElement && row.dataset.path !== undefined) {
        keyRow = row.dataset.path;
      }
    };
    addEventListener('focusin', onfocus);
    return () => removeEventListener('focusin', onfocus);
  });

  // **A live take this page began consumes Escape wherever focus is**: on a
  // wide page the sheet handler never runs, and an Escape meant to abandon a
  // take must not also close the box the take belongs to - the composer's own
  // rule. **Only this page's own UNSENT take claims it**: a take the record
  // shows (another surface's on this connection, or one this page never
  // armed), a submitted take draining its words, and another seat's open are
  // not this page's to cancel, so Escape still reaches the comment box, the
  // reply and the tree sheet.
  $effect(() => {
    const onDown = (event: KeyboardEvent): void => {
      if (event.key !== 'Escape') return;
      if (dictate.opening || (dictate.take !== null && !dictate.take.submitted)) {
        event.preventDefault();
        event.stopPropagation();
        cancelTake();
      }
    };
    window.addEventListener('keydown', onDown, true);
    return () => window.removeEventListener('keydown', onDown, true);
  });

  // Escape closes the open comment box, as its own hint says - and takes
  // the reader's target marks with it - and it closes an open reply the
  // same way.
  $effect(() => {
    if (comment.spot === null && reply.thread === null) return;
    const onkey = (event: KeyboardEvent) => {
      if (event.key !== 'Escape') return;
      if (comment.spot !== null) closeComposer();
      if (reply.thread !== null) {
        reply.thread = null;
        reply.draft = '';
      }
    };
    addEventListener('keydown', onkey);
    return () => removeEventListener('keydown', onkey);
  });

  $effect(() => {
    const tick = setInterval(() => (now = Date.now()), 30_000);
    return () => clearInterval(tick);
  });

  // The reader re-mounts on a file change; the jump's line applies once its
  // handle is in hand.
  $effect(() => {
    const held = reader;
    const line = pendingLine;
    if (held === null || line === null) return;
    held.targetLine(line);
    pendingLine = null;
  });

  const sends: Sends = {
    write,
    dispatch: (command) => connection.dispatch(command as never, slot),
  };

  /**
   * One write, and the re-read that carries its outcome: a refusal is drawn
   * where the reader acted, and only a landed write settles the drafts - a
   * refused one keeps the words.
   */
  async function write(command: unknown): Promise<SendOutcome> {
    busy = true;
    try {
      const body = await connection.dispatch(command as never, slot);
      refusal = null;
      return { went: true, body };
    } catch (why) {
      refusal = why instanceof Error ? why.message : String(why);
      return { went: false, body: null };
    } finally {
      busy = false;
      // **No re-read.** The store write announces `reviews_changed`, so the
      // seat's review fields arrive as a patch and this page draws its own
      // write from that delta.
    }
  }

  /**
   * Put the composer away and take the reader's target with it: the tint,
   * the gutter `+` and the orange rule belong to the open box, and closing
   * one without the other left the marks behind (measured live, the maintainer
   * 2026-10-17).
   */
  function closeComposer(): void {
    comment.spot = null;
    comment.draft = '';
    reader?.targetLine(null);
  }

  /** A line was pressed in the reader: the composer opens on it. The spot's
   *  side is always the new one - a file has no diff sides. */
  function commentOn(line: number): void {
    if (open === null) return;
    comment.spot = { path: open, side: 'new', line };
    comment.draft = '';
  }

  /** A rendered markdown block was pressed: its first source line is the
   *  anchor, the same line its `+` names. The block is the larger target;
   *  both capture the line's neighbours, which is what the tree-scope
   *  resolver needs to relocate a thread after the file moves. */
  function commentBlock(row: DocRow): void {
    commentOn(row.line);
  }

  async function commented(text: string): Promise<void> {
    const spot = comment.spot;
    const held = reader;
    if (spot === null || held === null) return;
    const lines = held.lines();
    const thread = newThread({
      path: spot.path,
      side: 'new',
      line: spot.line,
      text,
      // **The line's neighbours, for both presses.** The tree-scope resolver
      // relocates a moved thread only when the captured context carries the
      // lines around the anchor; a block's own lines run forward from it, so
      // they cannot. The `+` and the block press differ in the target's size,
      // not in what the anchor captures.
      context: contextForComment(lines, spot.line),
      lineText: lines[spot.line - 1] ?? '',
      baseRef: treeScope(slot),
      commit: null,
    });
    comment.busy = true;
    const { went } = await write(upsertCommand(slot, treeScope(slot), thread, text));
    comment.busy = false;
    if (!went) return;
    closeComposer();
  }

  async function replied(thread: ReviewThreadRecord, text: string): Promise<boolean> {
    reply.busy = true;
    const { went } = await write(
      upsertCommand(slot, treeScope(slot), withReply(thread, text), text),
    );
    reply.busy = false;
    if (!went) return false;
    reply.thread = null;
    reply.draft = '';
    return true;
  }

  /** Replace one turn's words: an upsert like every other write, so the
   *  store keeps the turn's identity and only the text moves. */
  async function editedTurn(
    thread: ReviewThreadRecord,
    index: number,
    text: string,
  ): Promise<boolean> {
    reply.busy = true;
    const { went } = await write(
      upsertCommand(slot, treeScope(slot), withEditedTurn(thread, index, text), text),
    );
    reply.busy = false;
    if (!went) return false;
    reply.thread = null;
    reply.index = null;
    reply.draft = '';
    return true;
  }

  /** The retraction, wherever its card is: a refused delete says so. */
  async function deleted(thread: ReviewThreadRecord): Promise<void> {
    const { went, body } = await write(deleteCommand(slot, treeScope(slot), thread.id));
    if (went && body !== true) refusal = 'the delete did not reach the store';
  }

  async function resolved(thread: ReviewThreadRecord): Promise<void> {
    await write(statusCommand(slot, treeScope(slot), thread.id, 'Resolved'));
  }

  async function reopened(thread: ReviewThreadRecord): Promise<void> {
    await reopenThread(sends, slot, treeScope(slot), thread.id, latestRound(treeRounds, thread));
  }

  async function finished(text: string | null): Promise<void> {
    const ids = unsealed.map((thread) => thread.id);
    if (ids.length === 0) return;
    summary.busy = true;
    const sealed = await finishRound(
      sends,
      slot,
      treeScope(slot),
      ids,
      text,
      roundHasWork(treeThreads, ids),
    );
    summary.busy = false;
    if (!sealed) return;
    summary.draft = '';
  }

  /** A rail row: open its file and put the reader on its line - from the
   *  conversation too, where the reader is not the tab that is up. */
  function jump(row: (typeof rows)[number]): void {
    tab = 'files';
    open = row.thread.anchor.path;
    pendingLine = row.line ?? row.thread.anchor.line;
    // A jumped file may not match the filter, and a tree without its row
    // would open the reader on nothing.
    filterBox.draft = '';
    reveal(row.thread.anchor.path);
  }

  const shown = $derived(matchedEntries(entries, query));
  const closed = $derived(foldsFor(shown, query, folded));
  const tree = $derived(indexTreeRows(shown, closed));

  /** Fold or open a folder, whichever the press or key asks for. A filter's
   *  tree is a match list, so its folds are not the reader's to set. */
  function fold(path: string): void {
    if (query.trim() !== '') return;
    folded = withFold(folded, path, !closed.has(path));
  }

  /** Open every folder above `path`, so a jump lands on a visible row. */
  function reveal(path: string): void {
    folded = openedForJump(folded, path);
  }

  /** Comments dropped on one file, from the seat-tree half - the row's pill. */
  function droppedCount(path: string): number {
    return threadsOnPath(treeThreads, path);
  }

  /** A status as a block-key segment: the named states as themselves, an
   *  unnamed one as one word rather than a stringified object. */
  function statusKey(status: ReviewThreadRecord['status']): string {
    return typeof status === 'string' ? status : 'unnamed';
  }

  /**
   * The blocks drawn under the open file's lines: its threads, and the
   * composer when one is open. A blocked key carries the reply state, so
   * opening a reply row re-mounts its thread's card with the box in it.
   */
  const blocks = $derived.by(() => {
    const out: ReaderBlock[] = [];
    if (open === null) return out;
    for (const row of rows) {
      if (row.thread.anchor.path !== open || row.line === null) continue;
      const id = row.thread.id;
      out.push({
        line: row.line,
        // The key carries the thread's own state: a card the key keeps is a
        // card CM does not re-mount, and a resolve, a reply or an EDIT would
        // leave its stale DOM (acts, chip, words) under the line (measured
        // live, the maintainer 2026-10-17 - the edit landed in the store and the card
        // read the old words until the stamp joined the key).
        key: `thread:${id}:${row.line}:${statusKey(row.thread.status)}:${row.thread.comments.length}:${row.thread.updated_at}:${reply.thread === id ? 'reply' : 'shut'}:${reply.thread === id && reply.index !== null ? `edit-${reply.index}` : 'noedit'}`,
        mount: (host) => {
          const held = mount(Inline, {
            target: host,
            props: {
              row,
              rounds: treeRounds,
              get now() {
                return now;
              },
              get busy() {
                return busy;
              },
              get replying() {
                return reply.thread === id && reply.index === null;
              },
              replyBox: reply,
              voice,
              editor,
              opened: openedResolved,
              onopen: (id: string) => openedResolved.add(id),
              oncollapse: (id: string) => openedResolved.delete(id),
              onrespond: () => {
                reply.thread = reply.thread === id ? null : id;
                reply.index = null;
                reply.draft = '';
              },
              onreply: (text: string) => void replied(row.thread, text),
              onresolve: () => void resolved(row.thread),
              onreopen: () => void reopened(row.thread),
              ondelete: () => void deleted(row.thread),
              onpress: () => (pressedIn = 'reply'),
              onhold: () => (panelIn = 'reply'),
              field: (el: HTMLElement | null) => {
                elements.reply = el;
                // The caret goes in with the box (the maintainer, 2026-10-17): respond
                // opens the box AND the keyboard, so no press is needed
                // before typing.
                el?.focus();
              },
            },
          });
          return () => void unmount(held);
        },
      });
    }
    const spot = comment.spot;
    if (spot !== null && spot.path === open) {
      out.push({
        line: spot.line,
        key: `comment:${spot.path}:${spot.line}`,
        mount: (host) => {
          const held = mount(WordsBox, {
            target: host,
            props: {
              class: 'rv-thread comment',
              headline: `${spot.path.split('/').pop() ?? ''} · line ${spot.line}`,
              placeholder: 'Comment on this line...',
              label: 'your comment',
              sendLabel: 'comment',
              box: comment,
              voice,
              onsend: (text: string) => void commented(text),
              oncancel: closeComposer,
              onabandon: cancelTake,
              onpress: () => (pressedIn = 'comment'),
              onhold: () => (panelIn = 'comment'),
              field: (el: HTMLElement | null) => {
                elements.comment = el;
                // The caret goes in with the box (the maintainer, 2026-10-15).
                el?.focus();
              },
            },
          });
          return () => void unmount(held);
        },
      });
    }
    return out;
  });

  $effect(() => {
    const held = reader;
    if (held === null) return;
    held.setBlocks(blocks);
  });

  /**
   * The page's blocks that land in one rendered-markdown row: its thread
   * cards and the open composer, the same objects the editor mounts. A
   * block's key is what re-mounts it when its state moves.
   *
   * **A block outside every row still draws**: one anchored in a hidden
   * frontmatter block goes under the first row, and one whose landing is
   * past the frozen snapshot's last line goes under the last row - the
   * editor path clamped to the document's last line, and the placement is
   * resolved against the CURRENT file while the read stays the snapshot it
   * was opened at. The rail and the card's own line still name its line.
   */
  function blocksUnder(row: DocRow, first: boolean, last: boolean): ReaderBlock[] {
    return blocks.filter((block) => {
      if (block.line >= row.line && block.line <= row.end) return true;
      if (first && block.line < row.line) return true;
      return last && block.line > row.end;
    });
  }

  /**
   * Mount one of the page's blocks into a rendered-markdown row: the mount
   * the editor's own widgets perform, for the reader that has no editor.
   */
  function landBlock(node: HTMLElement, block: ReaderBlock): { destroy: () => void } {
    return { destroy: block.mount(node) };
  }
</script>

{#snippet under(row: DocRow, first: boolean, last: boolean)}
  {#each blocksUnder(row, first, last) as block (block.key)}
    <div class="files-block" use:landBlock={block}></div>
  {/each}
{/snippet}

<div class="files-page">
  <header class="files-top">
    <a class="files-back" href={hrefForSlot(slot)}>&lt;- session</a>
    <h1>Files</h1>
    {#if record !== null}
      <span class="files-facts">
        {record.state.scan_cwd}<span class="files-sep">|</span>{entries.length} files
      </span>
    {/if}
    {#if repliesToRead > 0}
      <span class="files-loop">{repliesToRead} to read</span>
    {/if}
    <!-- The narrow doors: real buttons at every width, hidden by the sheet
         rules while the columns are there (never hover-only). -->
    <span class="files-sheets">
      {#if tab === 'files'}
        <button
          class="files-sheetbtn"
          type="button"
          aria-expanded={sheet === 'tree'}
          onclick={() => (sheet === 'tree' ? closeSheet() : openSheet('tree'))}>tree</button
        >
        <button
          class="files-sheetbtn"
          type="button"
          aria-expanded={sheet === 'comments'}
          onclick={() => (sheet === 'comments' ? closeSheet() : openSheet('comments'))}
          >comments ({rows.length})</button
        >
      {/if}
    </span>
  </header>

  {#if refusal !== null}
    <p class="files-said">{refusal}</p>
  {/if}

  <!-- **A failed or unnameable read is DRAWN, never folded to empty** (rule
       22): the derivations below hand `[]` to every non-read outcome, which
       is what makes the rail and the conversation draw the clean empty page
       - the review page's own two lines say so and this page owes the same
       (the orchestrator's gate, 2026-10-17). -->
  {#if record?.tree_reviews.threads.outcome === 'failed'}
    <p class="files-said">The threads could not be read: {record.tree_reviews.threads.value}</p>
  {:else if record?.tree_reviews.threads.outcome === 'unknown'}
    <p class="files-said">
      The threads read answered {String(record.tree_reviews.threads.value)}, which this build cannot
      name.
    </p>
  {/if}
  {#if record?.tree_reviews.reviews.outcome === 'failed'}
    <p class="files-said">The rounds could not be read: {record.tree_reviews.reviews.value}</p>
  {:else if record?.tree_reviews.reviews.outcome === 'unknown'}
    <p class="files-said">
      The rounds read answered {String(record.tree_reviews.reviews.value)}, which this build cannot
      name.
    </p>
  {/if}

  {#if read.refused !== null}
    <main class="files-main"><p class="files-quiet">{read.refused}</p></main>
  {:else if record === null}
    <main class="files-main"><p class="files-quiet">Reading the seat...</p></main>
  {:else if entries.length === 0}
    <main class="files-main"><p class="files-quiet">The seat's tree has no files.</p></main>
  {:else}
    <Tabs
      tabs={[
        { id: 'conversation', label: 'Conversation' },
        { id: 'files', label: 'Files', count: entries.length },
      ]}
      active={tab}
      label="files sections"
      onselect={(id) => {
        // The sheets are the files half's doors; one left open would hang
        // over the conversation with nothing behind it.
        if (id === 'conversation') closeSheet();
        tab = id as 'files' | 'conversation';
      }}
    />
    <div class="files-body" class:conv={tab === 'conversation'}>
      {#if tab === 'files'}
        <div class="files-side" class:sheet={sheet === 'tree'}>
          <button class="files-sheetclose" type="button" onclick={closeSheet}>done</button>
          <div
            class="files-filterrow line"
            class:takeline={filterBox.phase !== null}
            class:on={filterBox.phase !== null}
          >
            {#if filterBox.phase !== null}
              <TakeCard
                take={filterBox.take}
                wire={filterBox.wire}
                phase={filterBox.phase}
                silent={filterBox.silent}
                oncancel={cancelTake}
                spread
              />
            {:else}
              <input
                class="files-filter"
                type="text"
                placeholder="filter files"
                aria-label="filter files"
                data-editor="nowhere"
                bind:value={filterBox.draft}
                bind:this={filterEl}
              />
            {/if}
            {#if dictation}
              <DictateControl
                dictate={voice.dictate}
                onpress={() => {
                  pressedIn = 'filter';
                }}
                holdable={false}
              />
            {/if}
          </div>
          {#if filterBox.line !== null}
            <div class="files-dictateline {filterBox.line.tone}" role="status">
              {filterBox.line.text}
            </div>
          {/if}
          {#if tree.length === 0}
            <p class="files-quiet">No file matches this filter.</p>
          {:else}
            <FileTree
              rows={tree}
              heading="Tree"
              label="the seat's tree"
              count={entries.length}
              {closed}
              here={open}
              active={keyRow}
              foldable={query.trim() === ''}
              icon={(row: TreeRow<unknown>) =>
                row.kind === 'file'
                  ? fileIcon(row.path)
                  : folderIcon(row.path, !closed.has(row.path))}
              root={projectRow}
              ondir={fold}
              onfile={(path) => (open = path)}
            >
              {#snippet trailing(row: TreeRow<unknown>)}
                {@const dropped = droppedCount(row.path)}
                {#if dropped > 0}
                  <span class="rv-fcount"><span class="rv-ccnum">{dropped}</span></span>
                {/if}
              {/snippet}
            </FileTree>
          {/if}
        </div>
        <main class="files-main" aria-label="the file">
          {#if open === null}
            <p class="files-quiet">Pick a file from the tree.</p>
          {:else}
            <Reader
              {connection}
              {slot}
              path={open}
              oncomment={commentOn}
              onblock={commentBlock}
              {under}
              bind:handle={reader}
            />
          {/if}
        </main>
      {:else}
        <main class="files-main files-conv" aria-label="the conversation">
          <Conversation
            threads={treeThreads}
            rounds={treeRounds}
            drafts={draftIds}
            {busy}
            {now}
            {voice}
            {reply}
            noun="tree"
            known={treeRead}
            wide
            {editor}
            ondelete={(thread: ReviewThreadRecord) => void deleted(thread)}
            onreply={replied}
            onresolve={(thread: ReviewThreadRecord) => void resolved(thread)}
            onreopen={(thread: ReviewThreadRecord) => void reopened(thread)}
            onpress={() => (pressedIn = 'reply')}
            onhold={() => (panelIn = 'reply')}
            onfield={(el: HTMLElement | null) => (elements.reply = el)}
          />
        </main>
      {/if}
      {#if tab === 'files'}
        <div class="files-railhold" class:sheet={sheet === 'comments'}>
          <button class="files-sheetclose" type="button" onclick={closeSheet}>done</button>
          <Rail
            {rows}
            {repliesToRead}
            finishCount={unsealed.length}
            {busy}
            summaryBox={summary}
            {voice}
            onabandon={cancelTake}
            ondelete={(row: RailRow) => void deleted(row.thread)}
            onjump={jump}
            onfinish={(text) => void finished(text)}
            onpress={() => (pressedIn = 'summary')}
            onhold={() => (panelIn = 'summary')}
            onfield={(el) => (elements.summary = el)}
          />
        </div>
      {/if}
    </div>
  {/if}
</div>
