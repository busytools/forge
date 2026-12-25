<script lang="ts">
  import type { Snippet } from 'svelte';
  import { tick } from 'svelte';
  import { writable } from 'svelte/store';
  import { SvelteSet } from 'svelte/reactivity';

  import Brand from '../components/Brand.svelte';
  import Icon from '../components/Icon.svelte';
  import BrowserSurface from '../browser/BrowserSurface.svelte';
  import { drawsSurface } from '../browser/link';
  import { surface } from '../browser/surface.svelte';
  import type { Component } from 'svelte';
  import { setTerminalRecord } from '../terminal/record.svelte';
  import {
    closeTerminal,
    lowerForOtherSeat,
    openTerminal,
    sameSeat,
    surface as terminalSurface,
  } from '../terminal/surface.svelte';
  import { subjectKey } from '../protocol';
  import { report, type Connection } from '../socket';
  import type { BoardRead } from '../wire/board';
  import type { HomeWire } from '../wire/home';
  import type { SessionSlot } from '../wire/types';
  import SessionId from './SessionId.svelte';
  import Palette from './Palette.svelte';
  import Rail from './Rail.svelte';
  import { closingSeat } from './close';
  import { chosenAfterPop, railEntry, railOnTop, type RailSide } from './rail-history';
  import Queue from '../chat/Queue.svelte';
  import { emptyComposer } from '../composer/view';
  import type { PaletteVoice } from '../composer/palette-voice';
  import { rememberedRailMode, rememberRailMode, type RailMode } from './rail-mode';
  import { connectors } from '../chat/connectors.svelte';
  import { files } from '../chat/files.svelte';
  import { git } from '../chat/git.svelte';
  import { mcp } from '../chat/mcp.svelte';
  import { monitors } from '../chat/monitors.svelte';
  import { processes } from '../chat/processes.svelte';
  import { review } from '../chat/review.svelte';
  import { schedules } from '../chat/schedules.svelte';
  import { subagents } from '../chat/subagents.svelte';
  import { tasks } from '../chat/tasks.svelte';
  import { watchSession, type SessionRead } from './live';
  import { noteClockTick } from '../perf';
  import { askCompaction } from './scroll-ask';
  import {
    boardProjectOf,
    compactionFigure,
    chipState,
    gitStrip,
    headerFacts,
    mcpRows,
    monitorRows,
    orgNeeded,
    reviewRows,
    reviewSets,
    seatConnectorRows,
    seatScheduleRows,
    seatState,
    seatTree,
    taskRows,
    vaultAskPending,
    type ComposerProps,
    type ConversationProps,
  } from './view';
  import type { SessionRecord } from './wire';

  /**
   * The session page: the projects rail beside the chat column over one
   * sheet, with the composer and queue in flow at the chat column's foot.
   *
   * **The page owns the subscriptions and hands the other columns their
   * data.** The conversation and the composer are their own tasks' trees, so
   * they arrive as snippets rather than as imports: a page that imported them
   * would not build until both had landed, and this branch has to stand on its
   * own.
   */
  let {
    slot,
    connection,
    wire,
    board = { wire: null, refused: null },
    mark = null,
    conversation = null,
    composer = null,
    notice = null,
    noticeSpoken = null,
    dictation = false,
  }: {
    slot: SessionSlot;
    connection: Connection;
    /** The home's snapshot, which the rail, the header and four sections read. */
    wire: HomeWire;
    /**
     * The board's own read (#2517): the rail's task cells, the schedules and
     * the connector sets. The router holds it while a page that draws one is
     * open; absent, those cells draw nothing rather than the page failing.
     */
    board?: BoardRead;
    /** The brand the header's wordmark draws, as the home's own brand does. */
    mark?: string | null;
    /** The conversation column. Absent, the seat's own not-running state draws. */
    conversation?: Snippet<[ConversationProps]> | null;
    /** The box under it, which replaces itself while the seat cannot take keys. */
    composer?: Snippet<[ComposerProps]> | null;
    /**
     * The connection's own line for this page - a protocol skew, or a
     * reconnect - drawn in the rail footer where the build facts live. The
     * shell's strip would be an in-flow row above a `100dvh` page, which is
     * a page that scrolls.
     */
    notice?: string | null;
    /**
     * The same line with its moving age left out, for the rail's live
     * region. `null` when the line has nothing that moves.
     */
    noticeSpoken?: string | null;
    /** Whether this install offers dictation, which the terminal deck's mic
     *  rides with the composer's own. */
    dictation?: boolean;
  } = $props();

  // Raw: a read answers with a whole new record, so nothing here is mutated in
  // place, and `$state` would re-proxy the tree it is handed on every frame.
  let read = $state.raw<SessionRead>({ wire: null, refused: null, review: false });
  $effect(() => {
    // Read here rather than through `$derived`, so a seat change subscribes the
    // seat it moved to - the seat it left keeps both its record and its
    // subscription (live.ts's leave).
    const open = connection;
    const seat = slot;
    // The page answers for a seat only when it can: the dock that answers a
    // prompt lives in the composer, and declaring the role without one parks
    // every prompt on a reply nothing sends.
    return watchSession(open, seat, composer !== null).subscribe(($next) => {
      read = $next;
    });
  });

  const record: SessionRecord | null = $derived(read.wire);
  /** Whether the seat is holding a vault ask, which the chat's call rows read. */
  const vaultAskInFlight = $derived(vaultAskPending(record?.pending_asks ?? []));

  /**
   * The terminal row reads the record's own half.
   *
   * **The strip and the surface read one store**, so a page whose record has
   * not re-read still draws the terminal it was told about, and a record with
   * none draws no row at all.
   *
   * **A terminal that leaves the record has closed**, so a surface still
   * drawing it is lowered rather than left under a live bar. Only the Some to
   * None transition closes: a fresh record that has not read the terminal yet
   * must not lower a surface that is still opening.
   */
  let heldTerminal: number | null = null;
  $effect(() => {
    const held = record?.terminal ?? null;
    setTerminalRecord(slot, held);
    if (held !== null) {
      heldTerminal = held.id;
      return;
    }
    if (heldTerminal === null) return;
    heldTerminal = null;
    const at = terminalSurface.seat;
    if (
      at !== null &&
      at.org === slot.org &&
      at.project === slot.project &&
      at.label === slot.label
    ) {
      void closeTerminal();
    }
  });

  // **A raised terminal belongs to the seat it was opened on.** The page is
  // deliberately not keyed on the seat, so a switch keeps its instance; the
  // old surface would draw under the new seat's bar and its close would end
  // the old seat's shell. Lowering it keeps the old terminal running.
  $effect(() => {
    void lowerForOtherSeat(slot);
  });

  /**
   * **The terminal surface is its own chunk.** xterm.js and its addons are
   * the terminal's renderer, not the page's, and a session that never raises
   * the terminal should not download them.
   */
  let TerminalSurface = $state<Component<{
    connection: Connection;
    seat: SessionSlot;
    dictation?: boolean;
  }> | null>(null);
  $effect(() => {
    if (terminalSurface.phase === 'closed' || TerminalSurface !== null) return;
    void import('../terminal/Terminal.svelte')
      .then((module) => {
        TerminalSurface = module.default;
      })
      .catch((why: unknown) => {
        // **A chunk that did not load is lowered, not left opening.** The
        // terminal keeps running on the server, and the next show retries.
        console.warn('the terminal surface did not load', why);
        void closeTerminal();
      });
  });

  /**
   * The dispatch join follows the record: the chat's rows read their cards
   * from the store, so a row's liveness and the record's list are one fact
   * and cannot disagree.
   */
  $effect(() => {
    subagents.sync(record?.subagent_instances ?? null);
  });

  /**
   * The processes join follows the record the same way: the walk and the
   * seat's live task set move on different frames, and the strip's row reads
   * both from the one store. The outcomes come from the conversation's own
   * task frames, joined by the call id the row already carries.
   */
  const outcomes = $derived(record?.conversation.outcomes);
  $effect(() => {
    processes.sync(
      record?.processes ?? null,
      record?.background_tasks ?? null,
      record?.header.turn_in_flight ?? false,
      outcomes,
    );
  });

  /**
   * The connectors row follows the project's set on the BOARD, not the seat's
   * record: the subscription sets ride the project's own board row, and the
   * seat's own are the ones whose `team_role` names it.
   */
  $effect(() => {
    connectors.sync(seatConnectorRows(wire, board.wire, slot));
  });

  /**
   * The schedules row reads the page's own clock: a countdown is part of every
   * row, so the list re-derives as `now` moves rather than going stale between
   * board reads. A cron names the seat that created it, so the row keeps its
   * own label's set.
   */
  $effect(() => {
    schedules.sync(seatScheduleRows(board.wire, slot, $now));
  });

  /**
   * The MCP rows follow the seat's own record, not the home: the servers are
   * this session's own record read, and a failed read draws as itself.
   */
  $effect(() => {
    mcp.sync(mcpRows(record));
  });

  /**
   * The tree and the monitors are the seat's own reads; the tasks are the
   * project's set on the board. The monitors read `now` so a settled one's
   * age re-derives on the page's clock rather than going stale between reads.
   */
  $effect(() => {
    git.show(slot);
    git.sync(record === null ? null : gitStrip(record, slot, seatTree(wire, slot)));
  });
  /** Leaving the page names no seat, so an away seat's frames stop arming notes. */
  $effect(() => {
    return () => git.show(null);
  });
  /** The files slip is mandatory: it draws for every seat with a record,
   *  naming the tree it opens - a thread's worktree by its own name, the
   *  project's checkout as just the files. */
  $effect(() => {
    const cwd = record === null ? null : record.state.scan_cwd;
    const base =
      cwd === null
        ? null
        : (cwd
            .split('/')
            .filter((part) => part !== '')
            .pop() ?? null);
    files.sync(cwd, base !== null && base !== slot.project ? base : null);
  });
  $effect(() => {
    tasks.sync(
      taskRows(
        (boardProjectOf(board.wire, slot)?.rows ?? []).map((row) => row.task),
        slot,
      ),
    );
  });
  $effect(() => {
    monitors.sync(record === null ? null : monitorRows(record.monitors, $now));
  });
  $effect(() => {
    review.sync(reviewRows(record), reviewSets(record, $now));
  });
  const seat = $derived(seatState(wire, slot));
  /**
   * Whether the conversation column is still in its read wait: the first
   * page has not loaded, or a zero-turn window above a floor still has its
   * below-floor read owed and not refused. Rows landing, the floor ending
   * empty, or a refused read ends the wait.
   *
   * **Reported by the column**, which owns the turns: the band's line has to
   * agree with what the column is showing, and the column is the only thing
   * that knows when the wait ended.
   */
  let reading = $state(true);
  /** Whether this seat's name needs its org on the header line (#1707). */
  const collides = $derived(orgNeeded(wire, slot));
  const facts = $derived(record === null ? null : headerFacts(record.header));

  /**
   * The seams this page has already asked the core to start.
   *
   * The view this client replaced refused a second click on a seat that is
   * mid-spawn for the same reason: a second ask races the first, and the seat
   * scrambles. Here the ask is an effect rather than a click handler, so it
   * re-runs on every frame that touches the roster - and the roster names a
   * seat only once `Spawning` has landed, so without this the ask would repeat
   * until then.
   *
   * Nothing draws from it, so an ordinary `Set` would do - the reactive one
   * is what the sheet's lint takes for a mutable `Set`, and it costs nothing
   * here.
   */
  const asked = new SvelteSet<string>();

  /**
   * Start an orchestrator nothing is running behind, which is the same rail
   * click the view this client replaced made. A seat the roster names as
   * awake is up or on its way, and switching to it is what the route this
   * page is on already did.
   *
   * **A named orchestrator the roster has landed asleep is the same wake**
   * (#1704's rule: opening the page starts it), and the page's own words
   * promise the spawn either way - so the ask goes for a sleeping
   * orchestrator too, and the latch clears the moment the seat is up, so a
   * seat that goes away again in the same mount is a fresh wake rather than
   * a promise nothing keeps.
   *
   * A project's own orchestrator is the one seat the core can start by name:
   * a thread is spawned by the orchestrator that owns it, so a thread seat
   * with nothing behind it stays as it is rather than asking for a spawn the
   * core cannot place.
   *
   * **A seat this client just closed is never asked**: the mark is in force
   * because the close was made here, and the roster landing the seat asleep
   * is that close arriving, not a wake to start.
   *
   * The only refusal this can meet is the socket's own - the ask names a
   * project the roster carries, so the core has one to start, and its refusal
   * for a project it does not know cannot be reached from here.
   */
  $effect(() => {
    const open = connection;
    const seatSlot = slot;
    const key = subjectKey({ session: seatSlot });
    // The states the page starts an orchestrator for: nothing named, asleep, and a
    // seat a session ENDED on - the death is recorded, the page is where
    // it comes back, and the respawn is not silent (the row carried the
    // failure, and the recovery announces itself).
    //
    // **What stays parked**: a Failed row with no death behind it is a
    // spawn that never came up - a bad config, a refused credential - and
    // waking it would loop on the same failure, so `died` is what tells the
    // two apart. A seat waiting on sign-in is not here at all: its own
    // lifecycle is `AuthRequired`, which this wake has never asked for.
    const wake =
      seat.waking ||
      seat.lifecycle === 'Sleeping' ||
      seat.lifecycle === 'LoggedOut' ||
      (seat.lifecycle === 'Failed' && seat.died);
    if (!wake) {
      if (asked.has(key)) asked.delete(key);
      return;
    }
    if (seatSlot.label !== 'orchestrator' || closingSeat(seatSlot)) return;
    if (asked.has(key)) return;
    asked.add(key);
    try {
      void open.dispatch(
        {
          spawn_project: { project_name: seatSlot.project, launch_settings: {} },
        },
        seatSlot,
      );
    } catch (error) {
      // A closed socket has nothing to start: the seat keeps drawing its
      // not-running state, which is the truth about it - and the click did
      // nothing, so it is reported rather than swallowed.
      report('the spawn was not sent', error);
      asked.delete(key);
    }
  });
  // Beside the context figure, which is the row the view this client replaced
  // drew it on: the count belongs to the conversation and not to the header,
  // and the row is where a reader looks for it.
  const compactions = $derived(
    record === null ? null : compactionFigure(record.conversation.compaction_count),
  );

  /**
   * Whether the projects rail is over the session, and how it got there.
   *
   * **The rail is a column by default**, remembered per device; a reader who
   * chooses the hover mode, or a window below the width a column stops making
   * sense at, is given the chip instead. The chip's hover then summons the
   * peek (`summoned`, no scrim, no history - a mouse that only crossed the
   * chip dims nothing); Cmd+Left and the palette open it to stay
   * (`leftChosen`, scrim, history entry, Esc).
   */
  // jsdom carries no `matchMedia`, so the capability is part of having a DOM
  // at all here - without the check every mount under vitest throws.
  const hasDom = typeof window !== 'undefined' && typeof window.matchMedia === 'function';

  /** The rail's presence, which is a per-device preference (rail-mode.ts). */
  let railMode = $state<RailMode>(hasDom ? rememberedRailMode() : 'static');

  /** The width a static column folds to the overlay at, whatever the mode. */
  const BELOW_980 = '(max-width: 980px)';
  let narrow = $state(hasDom && window.matchMedia(BELOW_980).matches);
  $effect(() => {
    if (!hasDom) return;
    const mq = window.matchMedia(BELOW_980);
    const sync = () => (narrow = mq.matches);
    mq.addEventListener('change', sync);
    return () => mq.removeEventListener('change', sync);
  });

  const columned = $derived(railMode === 'static' && !narrow);

  // `null` and `false` are both "closed": the overlay opens by its own
  // doors, and a reader has not chosen it on arriving.
  let leftChosen = $state<boolean | null>(null);
  let summoned = $state(false);
  const overlaid = $derived(leftChosen === true || summoned);
  const leftShown = $derived(columned || overlaid);
  const peekOnly = $derived(!columned && summoned && leftChosen !== true);

  /** Set the preference: the pin and the rail's own close both land here. */
  function setRail(mode: RailMode) {
    railMode = mode;
    rememberRailMode(mode);
  }

  /** A shadow of the strip panels' grace: crossing the chip-to-rail gap lands. */
  let graced: ReturnType<typeof setTimeout> | null = null;

  function summon() {
    // **The fold decides, not the stored preference.** Wherever the rail is
    // not the column - the hover mode, or a static rail folded by the width -
    // the chip's hover summons it; a mouse-only reader at a folded width has
    // no other pointer door.
    if (columned) return;
    if (graced !== null) clearTimeout(graced);
    graced = null;
    summoned = true;
  }

  function unsummon() {
    if (graced !== null) clearTimeout(graced);
    graced = setTimeout(() => {
      graced = null;
      summoned = false;
    }, 250);
  }

  $effect(() => () => {
    if (graced !== null) clearTimeout(graced);
  });

  /** The chip's own data: the seats that want a person, fleet-wide. */
  const chip = $derived(chipState(wire));

  /**
   * A covering rail opens onto history, so Back closes what it opened; a rail
   * shown as a column takes no entry. The push and the pop's meaning are
   * `rail-history.ts`'s, so a click is not what they rest on.
   */
  let lastRail: RailSide | null = hasDom ? railOnTop(history.state) : null;
  let closedUnder: RailSide | null = null;

  /** The projects rail, opened to STAY: Cmd+Left or the palette's own verb. */
  function openRail() {
    // A static rail is already over the page; there is nothing to open.
    if (columned) return;
    summoned = false;
    // One entry covers the open state: a second opening joins it rather
    // than stacking a step of its own.
    if (lastRail === null) {
      history.pushState(railEntry(history.state), '', location.href);
      lastRail = 'left';
    }
    closedUnder = null;
    leftChosen = true;
  }

  function closeRail() {
    leftChosen = false;
    summoned = false;
    returnFromRail();
    if (railOnTop(history.state) === 'left') {
      history.back();
      return;
    }
    // The entry sits beneath another navigation's, where no pop can reach it
    // without leaving that page: it is stepped down instead, and the Back
    // that walks past it drops it without re-opening anything.
    closedUnder = 'left';
  }

  /**
   * **A rail that took the keyboard hands it back when it closes.** The
   * palette's peek hand-off focuses the rail; closing it (Escape, scrim, the
   * pane door or Back) must not leave the caret on the hidden aside or the
   * page body. The control the palette was opened from gets focus back while
   * it is still on screen, and the composer field when it is gone. A rail
   * closed while the keyboard was elsewhere on the page is left alone, so a
   * pane opened by another door never steals focus.
   */
  function returnFromRail(): void {
    const active = document.activeElement;
    const inRail = active instanceof Element && active.closest('.rail.left') !== null;
    const handoff = railHandoff;
    const back = railReturn;
    // **The hand-off is spent whatever the layout is**: a rail the palette
    // opened and the reader closed once it was the column no longer holds a
    // keyboard to give back, and a later rail closed by another door must
    // not steal focus through it.
    railHandoff = false;
    railReturn = null;
    if (columned) return;
    if (!handoff && !inRail) return;
    if (
      back !== null &&
      back.isConnected &&
      back !== document.body &&
      back.closest('.rail.left') === null
    ) {
      back.focus();
      return;
    }
    // **Never leave focus on the body or the hidden rail**: the composer
    // field first, then the dock's own, then a send-back note's editor while
    // one is open, then the header's always-present chip, which both pointer
    // kinds carry. **Only a rendered, focusable candidate takes the
    // keyboard**: a field under a covered ask body is not rendered, and a
    // browser refuses focus to anything hidden, so the hand-off moves on to
    // the next candidate rather than stopping on a field that never took the
    // key.
    for (const selector of [
      '[data-editor="composer"]',
      '[data-editor="dock"]',
      '[data-editor="feedback"]',
      '.session-page .needchip',
    ]) {
      const candidate = document.querySelector<HTMLElement>(selector);
      if (candidate === null) continue;
      if (candidate.closest('.ask-body.covered') !== null) continue;
      candidate.focus();
      if (document.activeElement === candidate) return;
    }
  }

  $effect(() => {
    const restore = () => {
      // Any pop is a navigation: the palette goes with the page it was over,
      // and the keyboard goes back to where it was before the palette took it.
      if (paletteOpen) {
        const back = opener;
        opener = null;
        if (back !== null && back.isConnected) back.focus();
      }
      paletteOpen = false;
      const landed = railOnTop(history.state);
      if (landed !== null && landed === closedUnder) {
        // The inert entry a close stepped down: dropped here, so it is
        // consumed rather than left as a step that shows nothing.
        closedUnder = null;
        lastRail = null;
        history.back();
        return;
      }
      const chosen = chosenAfterPop(history.state, lastRail, closedUnder);
      lastRail = landed;
      closedUnder = null;
      if (chosen === null) return;
      if (chosen.left === false) returnFromRail();
      leftChosen = chosen.left;
      summoned = false;
    };
    addEventListener('popstate', restore);
    return () => removeEventListener('popstate', restore);
  });

  /**
   * The palette: Cmd+K's own door, and the magnifier beside the chip where
   * there is no keyboard. Its entry rides the same history channel as the
   * rail's, so Android's Back closes what it opened.
   */
  let paletteOpen = $state(false);
  /**
   * The composer's dictation voice, handed up so the palette's search box drives
   * the page's one take. Null until the composer mounts, and with no composer.
   */
  let paletteVoice = $state<PaletteVoice | null>(null);
  function setPaletteVoice(voice: PaletteVoice | null): void {
    paletteVoice = voice;
  }
  /** Where the keyboard was before the palette took it. */
  let opener: HTMLElement | null = null;
  /**
   * Where the keyboard goes when the rail the palette's hand-off opened
   * closes: the control the palette itself was opened from. Null for any rail
   * opened by another door.
   */
  let railReturn: HTMLElement | null = null;
  /** Whether the covering rail standing now was opened by the palette's hand-off. */
  let railHandoff = false;

  function openPalette() {
    if (paletteOpen) return;
    opener = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    if (railOnTop(history.state) === null) {
      history.pushState(railEntry(history.state, 'palette'), '', location.href);
    }
    paletteOpen = true;
  }

  function closePalette() {
    paletteOpen = false;
    const back = opener;
    opener = null;
    if (back !== null && back.isConnected) back.focus();
    if (railOnTop(history.state) === 'palette') history.back();
  }

  /**
   * The palette's own peek: the palette closes and its history entry becomes
   * the RAIL's, rather than leaving a step under a step.
   *
   * Closing first and opening after would queue a `history.back()` that
   * resolves only after `openRail` has pushed - the pop would then land on
   * the entry beneath, the push would sit as an unreachable forward entry,
   * and one Back would leave the page instead of closing the rail.
   */
  function handOffToRail(): void {
    // **The palette's own opener is where the rail hands the keyboard back**:
    // closing the rail returns it there, or to the composer field when that
    // control is gone.
    railReturn = opener;
    railHandoff = true;
    paletteOpen = false;
    opener = null;
    if (railOnTop(history.state) === 'palette') {
      history.replaceState(railEntry(history.state), '', location.href);
      lastRail = 'left';
    }
    openRail();
    // **The keyboard goes to the rail it opened.** The palette's opener is
    // the hidden dock under the scrim, and leaving focus on the body let the
    // dock's palette-close guard take it - steering the reader's next keys at
    // a prompt they cannot see. Focus lands once the rail is visible.
    void tick().then(() => {
      document
        .querySelector<HTMLElement>('.session-page .rail.left')
        ?.focus({ preventScroll: true });
    });
  }

  /**
   * The rail's keyboard doors: Cmd+Left (or Ctrl+Left) opens the peek and
   * closes it again, and Escape closes it. Both stand down while a field has
   * the keyboard - Cmd+Left is the caret's own key and Escape belongs to
   * whatever the reader is typing in.
   */
  $effect(() => {
    const onkey = (event: KeyboardEvent) => {
      if (event.defaultPrevented) return;
      // **Cmd+J is the terminal pane's chord**, the way Cmd+K is the
      // palette's - and it is a toggle, so it is read above the surface gate
      // that stands the rest of the page's chords down while one is up.
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'j') {
        event.preventDefault();
        if (terminalSurface.phase !== 'closed') {
          void closeTerminal();
        } else if (read.refused === null) {
          // **A sessionless seat has no terminal door**: its read is refused,
          // so a surface raised here would run with no record to draw. The
          // strip's row says why; the chord stays quiet rather than undoing it.
          void openTerminal(slot, record?.terminal?.id ?? null);
        }
        return;
      }
      // **A live surface owns the keyboard**: Cmd+K belongs to the page
      // under the bar while the browser or the terminal is up, not to this
      // page's palette.
      if (surface.phase !== 'closed' || terminalSurface.phase !== 'closed') return;
      const target = event.target;
      const typing =
        target instanceof HTMLInputElement ||
        target instanceof HTMLTextAreaElement ||
        (target instanceof HTMLElement && target.isContentEditable);
      if ((event.metaKey || event.ctrlKey) && event.key.toLowerCase() === 'k') {
        event.preventDefault();
        if (paletteOpen) closePalette();
        else openPalette();
        return;
      }
      if (event.key === 'Escape') {
        if (paletteOpen) {
          closePalette();
          return;
        }
        if (typing || !leftShown) return;
        event.preventDefault();
        closeRail();
        return;
      }
      if (event.key !== 'ArrowLeft' || !(event.metaKey || event.ctrlKey)) return;
      if (typing) return;
      // The column is already shown; there is nothing to toggle over it.
      if (columned) return;
      event.preventDefault();
      if (overlaid) closeRail();
      else openRail();
    };
    window.addEventListener('keydown', onkey);
    return () => window.removeEventListener('keydown', onkey);
  });

  // One clock for the page: every age and every countdown reads against the
  // same now, so two rows a second apart cannot draw the same age differently.
  // Age is a function of time rather than of data, so a re-read needs an
  // update the fleet may never send.
  //
  // **A store rather than a state**, because the leaves that draw an age
  // subscribe to it directly: a tick re-renders the text it changes, not the
  // row tree the value was handed down through.
  const now = writable(Date.now());
  $effect(() => {
    now.set(Date.now());
    const tick = setInterval(() => {
      // Before the clock moves: the record measures the write, not the
      // timer's delay (#2782).
      noteClockTick(slot);
      now.set(Date.now());
    }, 30_000);
    return () => clearInterval(tick);
  });

  const conversationProps = $derived<ConversationProps>({
    waking: seat.waking,
    spawning: seat.lifecycle === 'Spawning',
    vaultAskPending: vaultAskInFlight,
    slot,
    connection,
    queue: seatQueue,
    onloaded: (loaded: boolean) => {
      reading = !loaded;
    },
  });
</script>

<div
  class="session-page"
  class:rail-static={columned}
  class:rail-open={overlaid && !columned}
  class:rail-peek={peekOnly}
>
  <!-- The scrim a summoned rail closes on. It is a click-catcher rather than
       a control: Escape is its keyboard door and the rail's own close chip
       is the visible one, so presentation is the honest role. -->
  <div class="scrim" role="presentation" onclick={() => closeRail()}></div>
  <Rail
    home={wire}
    board={board.wire}
    current={slot}
    {now}
    {connection}
    {notice}
    {noticeSpoken}
    engine={record?.header.engine ?? null}
    mode={railMode}
    onpin={() => setRail(railMode === 'static' ? 'hover' : 'static')}
    onenter={summon}
    onleave={unsummon}
  />
  <Palette
    open={paletteOpen}
    {wire}
    {slot}
    {connection}
    sessionId={facts?.sessionId ?? null}
    onclose={() => closePalette()}
    onpeek={columned ? null : () => handOffToRail()}
    voice={paletteVoice}
  />

  {#if surface.phase !== 'closed' && drawsSurface()}
    <!-- The browser's own surface, over the whole window: the page under
         it measures the box and draws the states; the shell draws the
         frames at exactly this rect (on the phone this page paints them on
         a canvas instead). **A sibling of the chat column, not a child**
         (#2726): the takeover bar renders in the composer inside
         `main.chat`, and its inert walk gates the composer's siblings
         (`.sess`, `.conv-body`) and the page-level siblings (rail, scrim,
         terminal surface), never `main.chat` itself, skipping any
         `.takeover` sibling by class. At page level the picture also stays
         clear of the composer wrapper and the gated chat subtree. -->
    <BrowserSurface {connection} />
  {/if}

  {#if terminalSurface.phase !== 'closed' && terminalSurface.seat !== null && sameSeat(terminalSurface.seat, slot)}
    <!-- The terminal's own surface, the browser takeover's sibling: a
         full-window layer with the terminal under a slim bar. It is hidden by
         default and raised by the strip row or a hand-off's Open.
         **xterm.js is its own chunk**: a session that never raises the
         terminal does not pay for the renderer. -->
    {#if TerminalSurface !== null}
      <TerminalSurface {connection} seat={slot} {dictation} />
    {/if}
  {/if}

  <main class="chat">
    <div class="sess">
      <!-- The chip: the brand's own mark as the face of the one projects
           control. It counts seats that want a PERSON - a question, a
           permission, a died turn, never a mere change - and its click is
           smart: exactly one, and it is not an error, goes straight to that
           seat; several, or any failure among them, goes to the home page to
           pick; none goes home too, from a quiet `projects` word. A real
           anchor, so keyboard, middle-click and new-tab all behave. Hover
           summons the rail as the peek. -->
      <a
        class="needchip"
        class:calm={chip.state === 'none' && notice === null}
        class:bad={chip.state === 'failed'}
        href={chip.href}
        title={notice ?? chip.label}
        aria-label={notice === null ? chip.label : `${chip.label}, ${notice}`}
        aria-expanded={leftShown}
        onpointerenter={(event) => {
          if (event.pointerType === 'mouse') summon();
        }}
        onpointerleave={(event) => {
          if (event.pointerType === 'mouse') unsummon();
        }}
      >
        <Brand name={mark} class="ch-mk" />
        <!-- The connection's own line lives in the rail footer, and the rail
             may be away: the chip is the page's visible pane element, so the
             stale read states itself here too. -->
        {#if notice !== null}
          <span class="dot warn ch-nd" aria-hidden="true"></span>
        {/if}
        {#if chip.state === 'none'}
          <span class="ch-w">projects</span>
        {:else if chip.state === 'failed'}
          <span class="dot needs ch-tri" aria-hidden="true"></span>
          <Icon name="x" class="ch-ic" />
        {:else}
          <span class="dot needs ch-tri" aria-hidden="true"></span>
          <span class="ch-n">{chip.count}</span>
        {/if}
      </a>
      <!-- The projects pane's door where there is no mouse (a coarse pointer
           only): hover and Cmd+Left are the mouse's and the keyboard's, so
           the rail is otherwise unreachable on a phone. The same rail the
           chip's hover peeks, opened to stay - scrim, history, Back. -->
      <button
        class="rail-btn"
        type="button"
        aria-label={overlaid ? 'close the projects pane' : 'open the projects pane'}
        aria-expanded={overlaid}
        onclick={() => {
          // The column is already the pane, so the door has nothing to
          // toggle there (the keyboard door's own guard).
          if (columned) return;
          if (overlaid) closeRail();
          else openRail();
        }}
      >
        <Icon name={overlaid ? 'out' : 'in'} class="ic" />
      </button>
      <!-- The palette's door where there is no keyboard (a coarse pointer
           only): the same palette Cmd+K opens. -->
      <button
        class="pal-btn"
        type="button"
        title="search seats and commands (Cmd+K)"
        aria-label="search seats and commands"
        onclick={() => openPalette()}
      >
        <Icon name="search" class="ic" />
      </button>
      <span class="dot {seat.mark}"></span>
      <!-- **The name leads and the org qualifies it** (#1707): the org shows
           only where the fleet makes the name ambiguous - an orchestrator's
           seat shows its project, a thread's its own label. -->
      {#if collides}<span class="mono dim f-org">{slot.org}/</span>{/if}
      <span class="nm">{seat.name}</span>
      {#if facts !== null}
        <span class="facts">
          {#if facts.sessionId !== null}
            <span class="fact f-session"
              ><span class="fk">session</span> <SessionId id={facts.sessionId} /></span
            >
          {/if}
          <!-- Effort rides the model it belongs to: a property of that choice,
               so it reads as the choice's suffix rather than a fact of its own,
               with the whole reading on the control's title. -->
          <span
            class="fact f-model"
            title={`model ${facts.model} ${'\u{b7}'} effort ${facts.effort}`}
            ><span class="fk">model</span> <span class="v">{facts.model}</span>
            <span class="eff">{facts.effort}</span></span
          >
          <span class="fact f-mode">
            <span class="fk">mode</span>
            {#if facts.mode !== null}<span class="perm {facts.mode.klass}">{facts.mode.wire}</span
              >{:else}<span class="perm">{'\u{2014}'}</span>{/if}
          </span>
          <!-- The conversation's context is one unit: how full it is, and how
               many times it has been cut. The track is drawn only for a usage
               that was reported - an empty track stands for an unknown value as
               readily as for a real zero, and nothing in the record says which
               of the two this is. -->
          <span class="cm fact f-ctx">
            <span class="fk">ctx</span>
            {#if facts.percent !== null}
              <span class="tk"><span class="fl" style={`width:${facts.percent}%`}></span></span>
            {/if}
            <span class="v">{facts.percent === null ? '\u{2014}' : `${facts.percent}%`}</span>
            {#if compactions !== null}
              <!-- Tappable: the count is a fact about the conversation, and the
                   one thing a reader wants from it is to see the latest cut -
                   so the click takes them there. -->
              {'\u{b7}'}
              <button
                class="f-comp"
                type="button"
                title="go to the latest compaction"
                onclick={askCompaction}>{compactions}</button
              >
            {/if}
          </span>
        </span>
        <!-- Everything the row had to fold, one tap away: the facts stay
             reachable at every width, which is what keeps the fold honest. -->
        <details class="more">
          <summary title="every fact"><Icon name="dots" /></summary>
          <div class="mfacts">
            {#if facts.sessionId !== null}
              <div class="kv">
                <span class="k">session</span>
                <span class="v"><SessionId id={facts.sessionId} /></span>
              </div>
            {/if}
            <div class="kv"><span class="k">model</span><span class="v">{facts.model}</span></div>
            <div class="kv"><span class="k">effort</span><span class="v">{facts.effort}</span></div>
            <div class="kv">
              <span class="k">mode</span>
              <span class="v"
                >{#if facts.mode !== null}<span class="perm {facts.mode.klass}"
                    >{facts.mode.wire}</span
                  >{:else}<span class="perm">{'\u{2014}'}</span>{/if}</span
              >
            </div>
            <!-- The conversation's context is one unit: how full it is, and
                 how many times it has been cut. The track is drawn only for a
                 usage that was reported - an empty track stands for an unknown
                 value as readily as for a real zero, and nothing in the record
                 says which of the two this is. -->
            <div class="kv cm">
              <span class="k">ctx</span>
              <span class="v"
                >{#if facts.percent !== null}<span class="tk"
                    ><span class="fl" style={`width:${facts.percent}%`}></span></span
                  >{/if}{facts.percent === null ? '\u{2014}' : `${facts.percent}%`}</span
              >
            </div>
            <!-- Tappable, because the count is a fact about the conversation
                 and the one thing a reader wants from it is to see the latest
                 cut. A session that never compacted draws no row rather than a
                 zero. -->
            {#if compactions !== null}
              <div class="kv">
                <span class="k">compactions</span>
                <span class="v"
                  ><button
                    class="f-comp"
                    type="button"
                    title="go to the latest compaction"
                    onclick={askCompaction}>{compactions}</button
                  ></span
                >
              </div>
            {/if}
          </div>
        </details>
      {/if}
    </div>

    <!-- The conversation's own box below the header: the list and the queue
         are its children, and the states the column pins to an edge - the
         older-page line at the top, the way back at the foot - anchor to THIS
         rather than to the page's column, where they would land behind the
         header. The column's element is the chat's own where a chat is
         mounted: it draws its own scroll viewport, and the sheet's `.conv`
         rules are that viewport's padding and scrollbar, so this wrapper
         carries none of them and adds no second scroller. -->
    <div class="conv-body">
      {#if read.refused !== null}
        <!-- The seat's own read was turned down: the server's words, above
             whatever the conversation still holds. The chat's copy answers
             the page's `more` on its own, so the page is not empty - only
             without the record - and the refusal is what says so. -->
        <p class="refused">This forge would not answer for the seat: {read.refused}</p>
      {/if}
      {#if read.resyncing}
        <!-- The stream skipped a version: the record stays drawn, and this
             says it may be a beat behind while one whole read lands. -->
        <p class="refused">Catching up with the server...</p>
      {/if}
      {#if read.loading !== true && (read.heldPatches ?? []).length > 0}
        <!-- Rule 25: a frame this client cannot place is kept and said, never
             dropped in silence. **A patch held while the first answer is
             still in flight is not a failure**: the answer on its way carries
             it, so it is not drawn as one. -->
        <p class="refused">
          {read.heldPatches?.length} server update{(read.heldPatches?.length ?? 0) === 1 ? '' : 's'}
          for the seat could not be read and
          {(read.heldPatches?.length ?? 0) === 1 ? 'was' : 'were'} kept
        </p>
      {/if}
      {#if conversation !== null}
        {@render conversation(conversationProps)}
      {:else if seat.waking || seat.lifecycle === 'Spawning'}
        <!-- The seat's own state. **The waking line is the band's**, so this
             column draws nothing for a seat coming up; the one line it keeps
             is the thread's, whose seat has no spawn coming and says so. -->
        <div class="conv">
          {#if !(seat.lifecycle === 'Spawning' || slot.label === 'orchestrator')}
            <div class="hold off">
              not running
              <span class="sub">{seat.reason ?? 'this seat has no session behind it'}</span>
            </div>
          {/if}
        </div>
      {/if}
    </div>

    <!-- The box draws the moment the seat is shown, not after its first read:
         the absent box was a read round-trip long (measured 128 ms on a cold
         open, 2026-10-09), and an empty record draws the idle box. It fills in
         when the seat's own record lands, which is where the turn's own state
         comes from - the stub claims none, so nothing here reads the connection
         (a server render reaches nothing). Writes carry the shown seat, so one
         made in the gap goes to the right place. -->
    {#if composer !== null}
      <div class="composer">
        {@render composer({
          record: record ?? emptyComposer(slot),
          slot,
          seat,
          refused: read.refused,
          connection,
          voice: wire.voice.enabled,
          reading,
          paletteOpen,
          onpalettevoice: setPaletteVoice,
        })}
      </div>
    {/if}
  </main>
</div>

<!-- The waiting prompts. The page owns the data; the chat column owns the
     place - between the turns and the pinned row, so the queue reads against
     what is running and the strip keeps its place right above the box. -->
{#snippet seatQueue()}
  {#if record !== null}
    <Queue rows={record.queue} ended={record.queue_ended ?? null} {slot} {connection} />
  {/if}
{/snippet}
