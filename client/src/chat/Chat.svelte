<script lang="ts">
  import { untrack, type Snippet } from 'svelte';
  import { VList, type VListHandle } from 'virtua/svelte';
  import { heldReserve, seedSizes } from './row-sizes';

  import Icon from '../components/Icon.svelte';
  import { cannotPaint } from '../paint';
  import {
    noteConversationOpened,
    noteDrawn,
    notePainted,
    noteScrollMove,
    type DrawnGeometry,
  } from '../perf';
  import { MORE_TURNS, subjectKey } from '../protocol';
  import { scrollAsk } from '../session/scroll-ask';
  import type { Connection } from '../socket';
  import type { SessionSlot } from '../wire/types';
  import { anchoredScroll, heldRow, type Anchor, type RowBox } from './anchor';
  import { latestCompaction } from './compaction-jump';
  import {
    Chat,
    HISTORY_WINDOW_BYTES,
    NOTHING,
    beingWritten,
    floorWaiting,
    inFlight,
    headMoved,
    type Conversation,
    type Turn as HeldTurn,
  } from './conversation';
  import {
    conversationsFor,
    places,
    rowHeightsFor,
    splitsFor,
    trackShown,
    turnSizesFor,
    type Place,
  } from './conversations';
  import { pileExtent } from './pile-extent.svelte';
  import { callOutputWatches, readCallOutput } from './call-read';
  import { dispatches, type DispatchAccess } from './dispatches.svelte';
  import { followBottom } from './follow-lift';
  import { glideTo as glideToward, wantsMotion } from './glide';
  import { outputs } from './outputs.svelte';
  import { pinnedRow } from './pinnedRow.svelte';
  import {
    chatRows,
    drawnRows,
    firstRowOf,
    rowOfCall,
    rowOfKey,
    wholeTurnKeys,
    type ChatRow,
  } from './rows';
  import Turn from './Turn.svelte';
  import { turnOfDispatch } from './dispatch-jump';
  import { callRow, reachableIds, reveal, subagents } from './subagents.svelte';
  import {
    heldFacts,
    NO_FACTS,
    pageFactsOf,
    turnFold,
    type PageFacts,
    type TurnInfo,
  } from './units';

  /**
   * The conversation: whole turns, virtualised.
   *
   * **The DOM holds what is on screen and the rest stays data**, which is what
   * lets a seat with a long history scroll without the page growing with it.
   *
   * **It opens at the latest turn.** The newest page is what the first ask
   * returns and the list is scrolled to its end once that page lands: a reader
   * arriving at a seat wants what was just said, not the beginning of a
   * conversation that may be days old.
   *
   * **It never regroups.** The turns arrive decided, one row each; a component
   * that derived a group from what it happened to hold is the defect this
   * whole design exists to prevent.
   */
  let {
    slot,
    connection,
    waking = false,
    spawning = false,
    vaultAskPending = false,
    queue = undefined,
    onloaded = () => {},
  }: {
    slot: SessionSlot;
    connection: Connection;
    /** The roster holds no session for this seat, which is its own state. */
    waking?: boolean;
    /** Whether the core is bringing the seat up, the waking line's other half. */
    spawning?: boolean;
    /** Whether the seat is holding a vault ask, which decides an in-flight
     *  vault call's waiting-versus-running chip. */
    vaultAskPending?: boolean;
    /** The waiting prompts, drawn above the pinned row: the page owns the
     *  queue's data, and its place is the column's foot. */
    queue?: Snippet | undefined;
    /** Report of whether the column's read wait is over: false while the
     *  first page has not loaded, or while a zero-turn window above a floor
     *  has its below-floor read still owed and not refused; true once rows
     *  land, the floor ends empty, or the read is refused. The band draws its
     *  wait from it. */
    onloaded?: (loaded: boolean) => void;
  } = $props();

  /** How near the top the reader has to be before the turns above are asked for. */
  const REACH = 400;
  /**
   * How much of the room a page above aims to fill.
   *
   * **A page is sized by height, not by a turn count** (#2398): a landing's
   * cost is the page's real height - the compensation rewrites the scroll by
   * it and the reader re-traverses it - and twenty turns are one screenful
   * in one session and thirty in another. A screen and a half is enough to
   * keep the next ask one pull away without making the jump large.
   */
  const PAGE_VIEWPORTS = 1.5;
  /**
   * What the list reserves for a row it has not measured yet, in pixels.
   *
   * **A chosen seed, not virtua's own running median.** Left unset, the list
   * re-estimates from the rows it has measured and applies that median to
   * every unmeasured row, so a small row arriving below the reader was
   * reserved at the median: the measured 66.5px row was drawn in a 270px
   * slot (#1555). This is a short turn's height by choice rather than a
   * measurement - the measured arrival was smaller. A wrong seed is
   * corrected by the row's own measurement a frame later, and the follow's
   * overhang check holds the pin until it is.
   */
  const ROW_ESTIMATE_PX = 120;
  /** How long a row's arrival mark stays on it, past the longest animation. */
  const ARRIVE_MS = 340;
  /** The longest a return's hold waits for a paint before it lifts anyway. */
  const HOLD_MAX_MS = 250;
  /** How many frames a restored place waits for its row to draw before giving it up. */
  const RESTORE_TRIES = 3;
  /** How many frames a capture after a jump waits for the layout to settle. */
  const CAPTURE_FRAMES = 6;
  /**
   * How long a restore keeps asking the list for a turn it has not drawn yet.
   *
   * The row's panel is the list's ONE item, and a large one - a long turn or a
   * live one - moves when the list measures it after a jump. Frames are the
   * unit the row is re-drawn on and milliseconds are the unit a mount is slow
   * in, so this is the budget for the second, not a retry of the first.
   */
  const RESTORE_MS = 1200;
  /** How far above the last pin counts as the reader when no input preceded it. */
  const DISARM_SLACK = 48;
  /** How far above the very end still counts as standing at the foot. */
  const FOOT_NEAR = 48;
  /**
   * How far short of its target a scroll read-back may land.
   *
   * **Browsers round `scrollTop` to a fraction of a pixel**, so a pin written
   * at the list's fractional model foot can read back below it - which is
   * still the foot, not a reader who moved.
   */
  const FOOT_QUANTUM = 1;
  /** How long after a wheel, touch or up-scrolling key its events read as the reader's. */
  const READER_WINDOW_MS = 250;
  /** The keys a focused row scrolls the column UP with, which are the ones that may disarm. */
  const SCROLL_UP_KEYS = new Set(['ArrowUp', 'PageUp', 'Home']);
  /** The keys that scroll the column DOWN, which aim the reader at the foot. */
  const SCROLL_DOWN_KEYS = new Set(['ArrowDown', 'PageDown', 'End']);

  /**
   * The conversation, held as a VALUE: a frame replaces the record rather than
   * changing it, so nothing in it needs tracking - deep state made every read
   * of every message a proxy call on each frame's re-derivation.
   */
  let held = $state.raw<Conversation>(NOTHING);

  // **The column reports whether its read wait is over.** The band draws the
  // read wait from it, and this column is the only thing that knows when the
  // first page landed. An empty window above a floor is still a read wait:
  // its history is below the floor and the floor walk has not landed it yet.
  $effect(() => {
    onloaded(held.loaded && !floorWaiting(held));
  });
  /**
   * The element that scrolls, which is the list's own viewport.
   *
   * Held so the follow can pin the foot by asking the BROWSER where it is:
   * the list's reported size is a measurement that lags a row that grew in
   * this update, and the element's own `scrollHeight` does not.
   */
  let viewport: HTMLElement | null = $state(null);
  /**
   * The list key the attached viewport belongs to, so a pin can tell the
   * current list's element from the one still standing while a keyed list
   * swap has not committed yet.
   */
  let viewportKey: string | null = null;
  /**
   * The conversation viewport's height in pixels, as the scroll viewport
   * measures it; `null` until the viewport attaches or its observer first
   * reads. A measured zero is a real measurement (an in-flow queue pile can
   * shrink the viewport to zero) and clamps the follow lift; only `null`
   * means there is no measurement yet and keeps the plain offset.
   */
  let viewHeight = $state<number | null>(null);
  /**
   * The conversation box's (`.conv-body`) measured height and the band above
   * the scroller (the box's 2px top inset plus any in-flow status lines), or
   * `null` when no box ancestor is mounted (a bare Chat in a test). Their
   * difference is the clear room the follow circle may occupy: a box that
   * reports layout with a room under 63px (including a room collapsed to zero
   * or negative by status lines) hides the circle rather than spilling over a
   * status line or the session header; a box reporting no layout (height 0,
   * jsdom) leaves it drawn.
   */
  let boxHeight = $state<number | null>(null);
  let bandHeight = $state(0);
  const roomHeight = $derived(boxHeight === null ? null : boxHeight - bandHeight);
  /**
   * The viewport's own top padding, read once where it is bound.
   *
   * The list's measured size stops at its content, so this is the whole of
   * the gap between the browser's scroll numbers and the list's own - the
   * difference the foot pin has to account for when it holds at the model
   * instead of at the browser's end.
   */
  let padTop = 0;
  /**
   * The list's own handle, for the one move the element cannot make: a jump
   * to a row that may not be drawn. `land` deliberately goes through the
   * element; finding an arbitrary past row needs the list's index math.
   */
  let list: VListHandle | null = $state(null);
  /**
   * The list mount a forced re-measure replaces (#2825).
   *
   * **`virtua` has no measure call.** Its range stays empty until its own
   * ResizeObserver reports the viewport, so a delivery that never lands is a
   * mounted list drawing zero rows; a fresh mount re-registers that observer,
   * which is what leaving the seat and coming back did by hand.
   */
  let listEpoch = $state(0);
  /**
   * The seat the held conversation belongs to, which the list's key and the
   * row-height stores (`rowSizes`, `rowHeights`) read instead of the `seat`
   * prop.
   *
   * **Not the prop itself**: a prop change renders the template before the
   * seat effect hands the arriving conversation over, so reading the prop
   * would mount the new seat's list holding the outgoing seat's rows, seed
   * its cache from those rows, and prune the arriving seat's remembered
   * heights against the outgoing seat's rows. The seat effect writes this
   * beside `held`, so the remount sees the arriving rows and the seat's own
   * memory together.
   */
  let heldSeat = $state<string | null>(null);
  /** Whether this open already forced one; a second would be the loop. */
  let remeasured = false;
  /** The frame a measurement check is waiting on, held so one schedule is outstanding. */
  let checkFrame: number | null = null;
  /** Where the column last left the reader, which its own pin's echo cannot disarm. */
  let placed: number | null = null;
  /** The seat `placed` was recorded on, so a re-run for the same seat keeps it. */
  let placedFor: string | null = null;
  /**
   * Whether this open has already reported its first painted row. The probe
   * keeps one per open; this keeps the turn lookup that feeds it off the
   * resize path once the record is written.
   */
  let paintNoted = false;
  /** When the reader's own input was last seen; null until a hand touches the column. */
  let readerAt: number | null = null;
  /** When the reader's own input was last seen heading toward the foot; null until a hand aims there. */
  let aimedAt: number | null = null;
  /**
   * The row the reader's own eye is on, held while they are away from the foot.
   *
   * **Measured in rows rather than pixels** (the rule the view this client
   * replaced kept, and `anchor.ts` carries the reasoning): the layout moves
   * under a reader who is not at the foot - a row measures taller once drawn,
   * a stretch is corrected as frames land - and an offset that stays put reads
   * as the page sliding under them (the maintainer, 2026-10-03). It goes the moment the
   * follow is back on, because the foot is where that reader wants to be.
   */
  let anchor: Anchor | null = null;
  /**
   * A place the column keeps alive without an anchor to hold it.
   *
   * Set by a give-up that kept a place above the row, and by an entry or
   * reload that skipped a given-up place; in both cases the landing's foot pin
   * echoes back with no anchor, and this latch keeps `rememberPlace` from
   * forgetting the place. It goes on the reader's own next gesture or send, or
   * when a later entry takes the place.
   */
  let placeKept = false;
  /**
   * The place a returning reader is being put back on, until the list draws
   * the row it names.
   *
   * **A fresh list mounts at its start**, so the row may be outside the drawn
   * window while this is set: the captures and the parked passes stand aside
   * until the scroll to its turn has drawn it, or the column would take the
   * top of the window as the reader's place.
   *
   * It carries the session the place was recorded in as well as the row: a
   * connection that opens a conversation before its occupant's id is known
   * still takes the saved place, and the id that arrives decides whether it
   * was this conversation's.
   */
  let restoring = $state<Place | null>(null);
  /** The frame the return's own scroll waits on, held so one schedule is outstanding. */
  let restoreFrame: number | null = null;
  /**
   * The claude session this column last saw on its seat, or null until one is
   * named.
   *
   * **A different id is a different conversation**, and the column stays
   * mounted across a `/new` or a `/resume`: the reader's row and their parked
   * state belong to the occupant that left, and the successor opens at its
   * latest the way a fresh entry does. A replacement that names the SAME id
   * is the same conversation reloading, and nothing is reset for it.
   */
  let shownSession: string | null = null;
  /** How many frames a restored place has waited for its row to draw. */
  let restoreTries = 0;
  /** When the restore being placed began, against [`RESTORE_MS`]. */
  let restoreStarted = 0;
  /**
   * The cursor the restore's own older ask went out from, or `null` until one
   * has gone out.
   *
   * Compared only against the outcome the Chat records for that ask's own
   * older-page landing, so a reconnect or snapshot page that leaves the cursor
   * unchanged is not mistaken for a repeated history.
   */
  let restoreCursor: string | null = null;
  /** The beat timer that re-runs the restore once an empty page may be asked again. */
  let restoreWakeTimer: ReturnType<typeof setTimeout> | null = null;
  /**
   * The list item the restore last asked for, so a wait is not a re-ask.
   *
   * A row whose item has not drawn yet is waited for, not re-scrolled frame
   * after frame: the ask repeated is the same offset, and the model only
   * moves it when a slice boundary does.
   */
  let restoreAsked: number | null = null;
  /**
   * The handle the restore last asked THROUGH.
   *
   * A list that remounts under a restore (a forced re-measure, a seat's
   * conversation swapped) takes its scroll with it: the same item index on
   * the new handle has never been asked for, so the wait would run to its
   * budget with the reader at the mount's start. The instance is compared,
   * not the index.
   */
  let restoreList: VListHandle | null = null;
  /**
   * Whether the entry's placement has settled.
   *
   * **The open places its reader; only a settled column follows.** While the
   * list's model is still catching up with the rows the mount drew, the foot
   * moves under a reader who has just arrived - holding at the model or
   * gliding to it walks them down the conversation. Every pass until the
   * model reaches the element's own end is the placement.
   */
  let openPlaced = false;
  let working: Chat | null = null;
  /**
   * The conversation built for one seat over one connection.
   *
   * **It is keyed on the seat's own name rather than on the props**, because
   * the page re-derives the object it hands this column on every read it
   * makes, and a live seat re-reads on every frame it emits: an effect keyed on
   * the props is torn down and rebuilt under each of them, which leaves the
   * column empty for as long as the next list takes to measure. A key is a
   * string, and a string is written only when it changes.
   */
  const seat = $derived(subjectKey({ session: slot }));
  /**
   * The seat the held conversation belongs to: the seat effect's write once
   * the column has run, and the prop until then (the first render, before the
   * effect has handed any conversation over).
   */
  const shownSeat = $derived(heldSeat ?? seat);

  /**
   * The column's dispatch binding: an expanded agent row asks for its own
   * transcript over this connection and this seat, watches it while open, and
   * drops it on collapse (`dispatches.svelte.ts`).
   *
   * **The seat and connection are snapshotted into the closures.** A row that
   * opened under one binding keeps that binding through a seat switch, and
   * its teardown must close the entry the binding opened - reading the live
   * props there named the new seat and left the old entry and server watch
   * behind.
   */
  const dispatch: DispatchAccess = $derived.by(() => {
    const conn = connection;
    const at = slot;
    return {
      open: (id: string) => dispatches.open(conn, at, id),
      close: (id: string) => dispatches.close(conn, at, id),
      earlier: (id: string) => dispatches.earlier(conn, at, id),
      view: (id: string) => dispatches.view(at, id),
    };
  });

  /**
   * Watches the column's open running call rows hold on its connection.
   *
   * Built in an effect rather than a derived: registering the seat listener
   * touches the connection, and a derived may not mutate state (the dev
   * fixture's listener set is reactive). The effect disposes the old watcher
   * when the seat or the connection changes, or the column unmounts.
   */
  let watchOutput: ((callId: string, watch: boolean) => void) | null = $state(null);

  $effect(() => {
    const watches = callOutputWatches(connection, slot);
    watchOutput = watches.set;
    return () => watches.dispose();
  });

  /** The seat and remeasure epoch the mounted list is keyed by. */
  const listKey = $derived(`${shownSeat}:${listEpoch}`);

  /** The newest turn, which is the one a running row is folded for. */
  const newestTurn = $derived(
    held.turns.length === 0 ? null : (held.turns[held.turns.length - 1] ?? null),
  );
  /**
   * The page facts the turns carry, resolved once and handed to every turn's
   * fold: a job started in one prompt and stopped in the next has its stop in
   * a LATER turn than the call it ends, and a sub-agent's ending arrives after
   * the turn that dispatched it, so no single turn can see both.
   *
   * **Kept at one object identity while their content holds**, so an unchanged
   * turn's memo hit compares them as one object rather than walking the sets
   * on every arriving frame.
   */
  let keptFacts: PageFacts = NO_FACTS;
  const facts = $derived.by((): PageFacts => {
    const base = pageFactsOf(held.turns);
    const next = base.vaultAskPending === vaultAskPending ? base : { ...base, vaultAskPending };
    keptFacts = heldFacts(keptFacts, next);
    return keptFacts;
  });
  /** The newest turn's key: the row the carried beat and the reader's echo ride. */
  const newest = $derived(newestTurn?.key ?? null);
  /**
   * The list's items: one per turn that draws any rows, except a turn too tall
   * to draw whole, whose units become items of their own (`chat/rows.ts`).
   *
   * **Every turn is folded here now, and the memo keeps that cheap.** The
   * guard asks the fold whether the turn draws anything: a turn that folds to
   * zero units would otherwise be handed to the list as an item with nothing
   * in it, which `.turn`'s 24px floor seats as a blank band between turns.
   * There is no cheap proxy for that answer - the frames a sub-agent turn
   * holds look like content and every one is either skipped or drawn
   * elsewhere - so the fold itself decides, and `turnFold` answers an unchanged
   * turn from its memo: a publish pays for the turns that moved and nothing
   * for the rest, and `Turn` draws from the same memo. The one event that
   * re-folds a held turn that did not grow is a change in the page's task
   * facts (a dispatch opening or a stop settling), which is resolved across
   * the page. The open pays one fold per held turn, as it must to know what
   * draws; every publish after it is the memo. The zero-row guard is the
   * fold's contract, not a second copy of its rules.
   *
   * **A held row is the one turn handed over without that question**: the
   * queue's emptied prompt row keeps its item and its measured reserve on
   * purpose (#1890), drawing nothing until the drain fills it.
   *
   * **A turn taller than any reader scrolls in one pass must not be one
   * item**, because the list virtualises ITEMS: one 90,000-pixel turn is one
   * item drawn in full whenever any part of it is on screen, which is the
   * whole transcript of that page in the DOM at once, laid out on the main
   * thread, and the black a reader meets scrolling up through it. Taken
   * apart, the list draws the slice they are looking at and the rest stays
   * data - what every other turn already gets.
   *
   * The fold handed here is the turn's own (`turnFold`), so a turn the list
   * has taken apart is folded once per frame rather than once per item.
   *
   * **The pin's row is stood aside BEFORE the slice, never after it.** Taken
   * after, a part whose only unit was that row renders with nothing in it and
   * still seats `.turn`'s 24px floor: an empty band at the foot for as long as
   * a long turn is being written. Filtering first is what keeps the list from
   * ever being handed an item that draws nothing; a whole turn whose only unit
   * is the carried row filters to none and is skipped the same way. `Turn`
   * stands the same row aside for a turn drawn whole, where the item keeps its
   * other units.
   */
  const rows = $derived(
    chatRows(held.turns, (turn) => {
      if (turn.held === true) return null;
      const units = turnFold(turn, slot, inFlight(turn), !inFlight(turn), facts);
      const carried = turn.key === newest ? carriedKey : null;
      return carried === null ? units : units.filter((unit) => unit.key !== carried);
    }),
  );
  /**
   * A turn's crossing from one row to parts, held while those parts measure.
   *
   * **A list sizes an item from its own estimate until the item reports**, and
   * the estimate the column gives it is a short turn's height - so on the
   * frame a turn becomes parts, each part is reserved at a fraction of what it
   * draws and the conversation's height falls by the difference. A reader at
   * the foot is clamped up with it and glided back as the parts report
   * (#d6c8dfb3: a 121-row turn crossing at 2,539px fell 477px).
   *
   * **The whole row's measured height is the one true number the crossing
   * has**, and the parts draw its rows: each is seeded in proportion to the
   * rows it draws, so the parts' first reports leave the height at or above
   * where the reader left it - a floor can only raise a part, never lower one.
   * The parts are mounted for the frames that takes, because a part outside
   * the list's window reports nothing and keeps the estimate.
   */
  interface SplitSeed {
    /** The turn whose row became parts. */
    turn: string;
    /** What each of its parts reserves, by the item's key. */
    px: Record<string, number>;
  }
  let splitSeed = $state<SplitSeed | null>(null);
  /** How many frames a seed holds for before it starts asking whether to let go. */
  const SEED_FRAMES = 2;
  /** The most frames a seed waits for parts that have not reported yet. */
  const SEED_TRIES = 8;
  /** The frame the seed's expiry is waiting on, held so one schedule stands. */
  let seedFrame: number | null = null;
  /** An empty mount list with an identity of its own, for an idle list. */
  const NO_MOUNTED: readonly number[] = [];

  // **Before the DOM updates**, so a seat return drops a stale whole-turn
  // height from the row cache before the remounted list reads its cache seed.
  //
  // **Not before the seat effect hands the kept conversation over.** On a mount
  // or remount the first flush runs with `held` still `NOTHING` and `heldSeat`
  // null; writing that empty pass would forget the connection's split/whole
  // tracking before the kept turns land - the same reason the height prune
  // below waits for the handover. Once `heldSeat` is set the handover has
  // landed, and an emptied record after it still resets the tracking through
  // the empty pass below.
  $effect.pre(() => {
    if (heldSeat === null) return;
    // The split/whole tracking is per seat on the connection, beside the
    // measured heights, so a fresh column restores which turns were whole rows
    // and which were already parts at the seat's last pass.
    const state = splitsFor(connection, shownSeat);
    const slices: Record<string, ChatRow<HeldTurn>[]> = {};
    const whole = wholeTurnKeys(rows);
    for (const row of rows) {
      if (row.part === null) continue;
      (slices[row.turn.key] ??= []).push(row);
    }
    const turns = Object.keys(slices);
    const fresh = turns.filter((turn) => !state.split.has(turn));
    const wasWhole = state.whole;
    state.split = new Set(turns);
    state.whole = whole;
    if (fresh.length === 0) return;
    // **The whole row's item height is not the head part's.** Both share the
    // turn's key, so an entry left under it when a whole row becomes parts
    // would seed a remount inside this crossing with the whole turn's height;
    // drop it for a turn that crossed and let the parts measure their own.
    //
    // **A part-turn whose tail parts have remembered heights was already
    // split and measured**, so it is not a crossing: it keeps every height it
    // has and arms no seed. **Only a turn that was whole at this seat's last
    // pass is a crossing.** A turn that was already parts there keeps any
    // entry under the turn's key - it is the head part's height, the head
    // keeping the turn's key - untouched, and arms no seed. Where the turn
    // really was whole, the remembered whole-row height is its total, dropped
    // here so it cannot seed the head part as if it were the whole; a whole
    // turn with no remembered entry falls back to the turn's own foot height
    // in `rowSizes`.
    const heights = untrack(() => rowHeights);
    const crossings: Array<[string, number]> = [];
    for (const turn of fresh) {
      const slice = slices[turn] ?? [];
      const measuredTail = slice.some((row) => row.key !== turn && heights.has(row.key));
      if (measuredTail) continue;
      if (!wasWhole.has(turn)) continue;
      const remembered = heights.get(turn);
      const total = remembered ?? untrack(() => rowSizes).sizeOf(turn);
      if (remembered !== undefined) heights.delete(turn);
      if (total !== undefined) crossings.push([turn, total]);
    }
    if (crossings.length === 0) return;
    // **Only where the reader is at the foot.** A split anywhere else is an
    // estimate correcting above the reader, which the list's own anchoring
    // already holds - and mounting every part outside a window that is
    // nowhere near them would be the cost the split exists to remove.
    if (!untrack(() => pinning())) return;
    // **One crossing at a time**: only the newest turn grows, so only it can
    // become parts on a pass, and a second seed would replace the first.
    for (const [turn, total] of crossings) {
      const slice = slices[turn] ?? [];
      if (slice.length === 0) continue;
      splitSeed = { turn, px: seedOf(total, slice) };
      armSeedExpiry();
      break;
    }
  });

  /**
   * What each part reserves: the whole row's height in proportion to the rows
   * the part draws.
   *
   * **Rows rather than parts**, because a part's share of the turn is what it
   * draws - a tail of one row is not owed a full slice's height.
   */
  function seedOf(total: number, slice: readonly ChatRow<HeldTurn>[]): Record<string, number> {
    const counts = slice.map((row) =>
      row.part === null ? 0 : row.part.units.reduce((sum, unit) => sum + drawnRows(unit), 0),
    );
    const rowsAll = counts.reduce((sum, at) => sum + at, 0);
    const seed: Record<string, number> = {};
    if (rowsAll === 0) return seed;
    for (const [at, row] of slice.entries()) {
      seed[row.key] = Math.round((total * (counts[at] ?? 0)) / rowsAll);
    }
    return seed;
  }

  /**
   * Whether every part of the seeded turn has a size of its own.
   *
   * **The one that never reported is the estimate the seed exists to
   * replace**: the list keeps `-1` for it, and letting the seed go hands that
   * part back to a short turn's height.
   */
  function everyPartReported(seed: SplitSeed): boolean {
    if (list === null) return false;
    const sizes = list.getCache()[0];
    let at = 0;
    for (const row of rows) {
      if (row.turn.key === seed.turn && (sizes[at] ?? -1) === -1) return false;
      at += 1;
    }
    return true;
  }

  /**
   * Let the seed go once the parts have had their frames to report.
   *
   * **A report that has not arrived is not the seed's to lose**: dropping the
   * floors while a part is still unmeasured hands it back to the estimate,
   * which is the fall the seed was armed against. So the seed waits for the
   * reports, bounded so a part the list never draws cannot hold it forever.
   */
  function armSeedExpiry(): void {
    if (seedFrame !== null) cancelAnimationFrame(seedFrame);
    let left = SEED_FRAMES;
    let tries = 0;
    const step = (): void => {
      seedFrame = null;
      const seed = splitSeed;
      if (seed === null) return;
      left -= 1;
      tries += 1;
      if (left > 0) {
        seedFrame = requestAnimationFrame(step);
        return;
      }
      if (!everyPartReported(seed) && tries < SEED_TRIES) {
        seedFrame = requestAnimationFrame(step);
        return;
      }
      splitSeed = null;
    };
    seedFrame = requestAnimationFrame(step);
  }
  $effect(() => () => {
    if (seedFrame !== null) cancelAnimationFrame(seedFrame);
  });

  /** What a part's wrapper reserves while a crossing is held, if anything. */
  function seedPx(row: ChatRow<HeldTurn>): string | undefined {
    const seed = splitSeed;
    if (seed === null || seed.turn !== row.turn.key) return undefined;
    const px = seed.px[row.key];
    return px === undefined || px <= 0 ? undefined : `${px}px`;
  }

  /**
   * The items the list mounts whatever its window says, while a crossing's
   * parts report: every part of the seeded turn.
   */
  const mountedForSeed = $derived.by((): readonly number[] => {
    const seed = splitSeed;
    if (seed === null) return NO_MOUNTED;
    const out: number[] = [];
    for (const [at, row] of rows.entries()) if (row.turn.key === seed.turn) out.push(at);
    return out;
  });
  /**
   * The row keys each turn has already shown, by the row's own `data-k`, and
   * the turns seen at all.
   *
   * **The row's key, not the DOM's shape.** The list re-creates a row's node
   * whenever it leaves and re-enters the drawn window, and a fold rebuild
   * re-creates it in place - so a mark read off the wrapper's last child
   * replays the entrance for rows the reader has already seen, and the same
   * row can enter several times inside one turn. The key is the one name a
   * row keeps across all of that, so a key seen once is never marked again.
   *
   * **A turn drawn whole is seeded from the MODEL, not from DOM nodes**: the
   * list renders its first items after the column attaches, so an attach-time
   * scan of the DOM sees nothing - and a return into a seat whose newest turn
   * was built by frames would otherwise enter every row of it at once.
   */
  let arrived: Record<string, Record<string, true>> = {};
  let seenTurn: Record<string, true> = {};

  /** Whether this row has arrived in this turn before. */
  function hasArrived(turn: string, key: string): boolean {
    return arrived[turn]?.[key] === true;
  }

  /** Record a row as arrived, keeping the record to the turns the column holds. */
  function recordArrival(turn: string, key: string): void {
    let rows = arrived[turn];
    if (rows === undefined) {
      rows = {};
      arrived[turn] = rows;
    }
    rows[key] = true;
    // **Bounded to the turns the column holds**, on every insert: a turn the
    // window no longer draws cannot be drawn again, so its keys go with it.
    // The turn being recorded is kept even when `held` is still the outgoing
    // conversation's - seeding a switch happens before the new record is drawn.
    const drawing: Record<string, true> = { [turn]: true };
    for (const turn of held.turns) drawing[turn.key] = true;
    for (const drawn of Object.keys(arrived)) {
      if (drawing[drawn] !== true) delete arrived[drawn];
    }
    // The turn record is bounded the same way: a turn the column no longer
    // holds cannot become the newest again.
    for (const seen of Object.keys(seenTurn)) {
      if (drawing[seen] !== true) delete seenTurn[seen];
    }
  }

  /**
   * Every drawn row key of one turn, as the fold names them.
   *
   * The DOM's keys are the fold's: a unit or the reader's own block is
   * `<turn>:<unit key>`, and a call row is `call-<call key>` under its unit.
   * The leaf kinds without a row of their own, and cards, carry none.
   *
   * **The page facts are the fold's own argument**: a stop the page holds
   * lands on the row it ends, so the same turn keys differently with and
   * without them, and the seed has to name what the render will draw.
   */
  function drawnKeys(turn: HeldTurn, facts: PageFacts): string[] {
    const keys: string[] = [];
    const units = turnFold(turn, slot, inFlight(turn), !inFlight(turn), facts);
    for (const unit of units) {
      keys.push(`${turn.key}:${unit.key}`);
      if (unit.kind !== 'leaves') continue;
      for (const row of unit.rows) if (row.tag === 'call') keys.push(`call-${row.key}`);
    }
    return keys;
  }

  /** Record a turn already on screen as arrived, whatever built it. */
  function seedDrawn(turn: HeldTurn | null, facts: PageFacts): void {
    if (turn === null) return;
    seenTurn[turn.key] = true;
    for (const key of drawnKeys(turn, facts)) recordArrival(turn.key, key);
  }

  /**
   * A turn seen for the first time.
   *
   * **How it first arrives decides.** A frame-built turn is about to draw its
   * first row, and that row is an arrival; a turn a page drew is already on
   * the page, so its rows are recorded before they reach the DOM and open
   * still. A page that merges onto a turn being written is neither - the turn
   * is already seen, and the rows it carries are ones the reader never saw,
   * so they enter.
   */
  function firstSight(
    turn: HeldTurn | null,
    turns: readonly { messages: readonly unknown[] }[],
  ): void {
    if (turn === null || seenTurn[turn.key] === true) return;
    if (turn.live) {
      seenTurn[turn.key] = true;
      return;
    }
    // **The facts are walked only where they are used.** They are the
    // render's own fold argument, and the live path must not pay a second page
    // walk per frame - which it would if the caller evaluated them before
    // these guards.
    seedDrawn(turn, pageFactsOf(turns));
  }

  /** Mark one row as having just arrived, and take the mark back after it. */
  function enter(row: HTMLElement): void {
    row.classList.add('arrive');
    // **The mark goes when the LAST animation ends**, not when the shorter
    // one does: a fade outlasting the rise would be cut short by a clear
    // keyed on the rise. Both are awaited, and the timer is the fallback for
    // a node a stilled animation never reaches.
    let timer: ReturnType<typeof setTimeout> | null = null;
    let sawFade = false;
    let sawRise = false;
    const clear = (event: AnimationEvent): void => {
      if (event.animationName === 'arrive-fade') sawFade = true;
      else if (event.animationName === 'arrive-rise') sawRise = true;
      else return;
      if (!sawFade || !sawRise) return;
      row.classList.remove('arrive');
      row.removeEventListener('animationend', clear);
      if (timer !== null) clearTimeout(timer);
    };
    row.addEventListener('animationend', clear);
    timer = setTimeout(() => {
      row.classList.remove('arrive');
      row.removeEventListener('animationend', clear);
    }, ARRIVE_MS);
  }

  /**
   * Every `[data-k]` key one inserted node brought into this turn.
   *
   * **The turn's own `data-t` decides whose rows these are**, here rather
   * than again in `rowsIn`: a node that brought no key of this turn is not
   * this turn's insertion at all.
   */
  function keysIn(node: Element, turn: string): string[] {
    const out: string[] = [];
    for (const row of node.querySelectorAll('[data-k]')) {
      if (row.closest('[data-t]')?.getAttribute('data-t') !== turn) continue;
      const key = row.getAttribute('data-k');
      if (key !== null) out.push(key);
    }
    if (node.matches('[data-k]') && node.closest('[data-t]')?.getAttribute('data-t') === turn) {
      const own = node.getAttribute('data-k');
      if (own !== null) out.push(own);
    }
    return out;
  }

  /**
   * The rows one inserted node brought with it, outermost only.
   *
   * A new unit and the call row inside it arrive together, and entering both
   * would run the entrance inside itself; the outermost row is the one the
   * reader sees arrive. A row inserted inside a unit already drawn is its own
   * outermost, so a call joining a run enters on its own. Which turn's rows
   * these are was already answered by `keysIn`, whose filter is the one guard.
   */
  function rowsIn(node: Element): HTMLElement[] {
    if (node.matches('[data-k]')) {
      return [node as HTMLElement];
    }
    const out: HTMLElement[] = [];
    for (const row of node.querySelectorAll('[data-k]')) {
      const outer = row.parentElement?.closest('[data-k]');
      if (outer !== null && outer !== undefined && node.contains(outer)) continue;
      out.push(row as HTMLElement);
    }
    return out;
  }

  /**
   * Ask the core for a call's own output, on the row's behalf.
   *
   * The ask rather than the read: the file the CLI streamed a backgrounded
   * command's output to is named by the task's own frames, which the core
   * holds - and the answer comes back as a `call_output` update this
   * conversation folds into the store the row reads.
   *
   * The ask goes out only when `outputs.ask` grants it. The outstanding grant
   * is retired by `outputs.post` when the answer lands, removed by
   * `outputs.release` when the send fails or throws, and an ask at or past
   * `ASK_STALE_MS` is treated as stale and replaced by the next ask. The
   * settle ask passes `final = true` and supersedes a fresh non-final tick
   * ask (never a fresh final one).
   */
  function readOutput(callId: string, final = false): void {
    readCallOutput(outputs, connection, slot, callId, final);
  }
  /**
   * The eight most recently shown seats' conversations, held across page
   * mounts.
   *
   * **Module state, not the column's** (`chat/conversations.ts`): the column
   * unmounts when the reader leaves the session page, and a Home round trip
   * must not lose what the frames kept current for a held seat - the seat's
   * subscription outlives the page, so no snapshot comes back to seed a fresh
   * one. An evicted seat returns through the fresh-Chat seed and newest-page
   * read path below: `trackShown` releases its conversation, so a return seeds
   * from the store and asks one newest-page read.
   *
   * **Nothing draws from either map, and every read of them is untracked**: the
   * seat on screen is `held` above, and a tracked read here would make the
   * effect below depend on the entry the subscription writes on every frame,
   * re-running it per frame with nothing about the seat changed.
   */
  const conversations = () => conversationsFor(connection);
  /**
   * Pages of older turns the column asked for and has not yet settled.
   *
   * **It says a page is coming, never what the change will be** - which is why
   * the list is told the change itself (see `shift` below) rather than this
   * count. Counted rather than flagged because the asks are edges: an ask the
   * socket refused arms nothing, and a second ask still in flight must not be
   * disarmed by the first page landing. Only the asks the column itself
   * launches (`loadOlder`, and the beat timer's `retryCut`) increment it; the
   * conversation's own asks - a return's refresh, a `walkTo` step, the
   * fresh-fill pull in `takePage` - settle without draining it.
   */
  let outstanding = $state(0);
  /**
   * Whether a seat the column already holds is being entered, until the frame
   * it drew has painted.
   *
   * **A return draws its held row before it pays a history read**: the paging
   * triggers ride the list's first measurements, which a browser delivers
   * before the paint, so the fetch could leave for a row the reader had not
   * seen (#2572 retro). The walk the hold refuses is run when it lifts.
   */
  let entering = false;
  /** Which entry the hold belongs to, so only the newest one lifts it. */
  let entered = 0;
  /** Whether the last prepend has landed but the layout has not settled yet. */
  let settling = $state(false);
  /** The prepend count this component has already accounted for. */
  let accounted = 0;
  /** The dropped-ask count this component has already drained against. */
  let drained = 0;
  /** The ask-settlement count this component has already drained against. */
  let settledCount = 0;
  /**
   * The sizes the layout was last left in, which tell a reader moving from a
   * layout moving.
   *
   * Written by every event the handler reads, bar a return's own placement -
   * which skips the comparison - and by every pin - `land()`, the glide's
   * completion and `restoreAnchor` - because a pin leaves a layout the event
   * after it compares against, and its echo may not have been delivered when
   * the reader's next move arrives.
   */
  let lastSeen = { content: 0, room: 0 };
  /** The offset the last pin wrote, so the event it comes back as is not read as the reader's. */
  let pinEcho: { at: number; foot: boolean; height: number; room: number } | null = null;
  /**
   * Whether the reader's own place was the foot when the column last heard
   * from them.
   *
   * **The pin's one condition, besides the reader's own send or answer.** The follow
   * flag says the reader wants the newest end; this says they are standing at
   * it, so an arrival may carry them with it. It goes false on the reader's
   * own move away and comes back only where a pin or a scroll leaves them at
   * the end - so a follow re-armed by an arrival holds a parked reader where
   * they are instead of yanking them down.
   *
   * Reactive, because the way-back control is drawn from it: a reader whose
   * follow is on but whose pin cannot fire needs the door back.
   */
  let footHeld = $state(true);
  /**
   * How many turns have landed since the reader parked, which the circle
   * carries while it is drawn.
   *
   * **Counted against the turn the reader parked after**, not against a
   * length: a prepend above them moves the length without moving their foot,
   * and a page that merges repeated turns shrinks it again. A turn is counted
   * once however many frames stream it, because only a new TURN moves the
   * index, never a frame joining the one already there.
   */
  let badge = $state(0);
  /** The newest turn's key at the moment the reader parked; null when following. */
  let badgeFrom: string | null = null;
  /** What cancels the glide in flight, the foot it aims at, and its last write. */
  let glideStop: (() => void) | null = null;
  let glideTarget: number | null = null;
  let glideAt = 0;
  /**
   * Whether the reader is away from the foot, which is what the circle and
   * its badge answer to.
   *
   * **Not the follow flag alone.** The follow can be on with its pin unable
   * to fire (the third state the way back and the observer's restore already
   * serve), and that reader is still parked: they are owed the count of what
   * landed while they read.
   */
  const parked = $derived(!held.following || !pinning());
  /** The queue pile's height for this seat, which the follow circle clears. */
  const pileHeight = $derived(pileExtent.of(seat));
  /**
   * Lifts the follow circle above a queue pile drawn in flow above the
   * composer: the pile's box sits its own height above the composer top plus
   * the 8px gap, and the circle keeps the 14px gap it uses above the
   * composer. No pile drawn leaves the stylesheet's own `bottom: 14px` in
   * charge.
   *
   * **Clamped to the clear room below any status lines**, which is the
   * shrunk scroller viewport (`viewHeight`) plus the pile and its 8px bottom
   * margin, or the measured `.conv-body` height less the band above the
   * scroller when the box is mounted: a pile deeper than the column cannot
   * lift the circle past the conversation's top edge, over a status line or
   * over the session header, keeping the circle 14px under that edge. The
   * `Math.max(14, ...)` floor engages when the room is under 72px tall (the
   * 44px circle plus the two 14px gaps), so the bottom offset never drops
   * below the 14px bottom gap. A measured zero viewport still clamps; an
   * unmeasured one (`viewHeight === null`, before the scroller attaches) keeps
   * the plain offset.
   */
  const followLift = $derived(followBottom(pileHeight, viewHeight, roomHeight));
  /** Whether a laid-out conversation box leaves a room too short to hold the
   * 44px follow circle with its 14px foot gap and the badge's 5px overhang
   * (including a room collapsed to zero or negative by status lines); the
   * circle is not drawn there rather than landing over a status line or the
   * session header. A box reporting no layout (height 0) does not hide it. */
  const followHidden = $derived(
    boxHeight !== null && boxHeight > 0 && roomHeight !== null && roomHeight < 63,
  );
  /** Whether the follow button is drawn: parked, with room for it, over a
   * list that draws items. The zero-row hold branch has no list and no
   * button, so this covers that unmount as well as the short room and the
   * reader's own activation. */
  const followShown = $derived(parked && !followHidden && rows.length > 0);
  /** The non-list conversation box, a programmatic focus target (tabindex
   * -1, not a Tab stop): where focus returns when the list and its scroller
   * have unmounted. */
  let holdBox = $state<HTMLElement | null>(null);
  /** Whether the non-list hold box, or a control inside it, holds keyboard
   * focus, so its own replacement (a list returning, or another hold branch)
   * takes the same handback the follow circle's unmount does. */
  let holdFocused = $state(false);
  /**
   * Whether focus was handed to the hold box for a Retry on a refused
   * conversation that draws no rows (zero turns, or held turns folding to no
   * rows) whose control goes disabled while its ask is in flight, and should
   * return to the Retry control when the refusal lands back on screen.
   */
  let retryFocusOwed = $state(false);
  function holdBoxAttach(node: HTMLElement): () => void {
    node.tabIndex = -1;
    holdBox = node;
    const onFocusIn = () => {
      holdFocused = true;
    };
    const onFocusOut = (event: FocusEvent) => {
      const next = event.relatedTarget;
      if (next instanceof Node && node.contains(next)) return;
      if (next !== null) {
        holdFocused = false;
        return;
      }
      // **Chromium fires focusout with a null relatedTarget synchronously when
      // a focused node is removed, before it disconnects**: defer the state
      // write to a microtask so none runs during removal, and clear only when
      // the node is still connected and focus is outside, matching Queue's
      // pile handback.
      queueMicrotask(() => {
        if (!node.isConnected) return;
        if (node.contains(document.activeElement)) return;
        holdFocused = false;
      });
    };
    node.addEventListener('focusin', onFocusIn);
    node.addEventListener('focusout', onFocusOut);
    return () => {
      node.removeEventListener('focusin', onFocusIn);
      node.removeEventListener('focusout', onFocusOut);
      if (holdBox === node) holdBox = null;
      if (holdFocused) {
        holdFocused = false;
        handback = true;
      }
    };
  }
  /** Whether the follow button holds keyboard focus, so hiding or unmounting
   * it (the room dropping below its minimum, the button's own activation, or
   * a zero-row update replacing the list branch) can hand focus back to the
   * conversation instead of dropping it on the document body. */
  let followFocused = $state(false);
  /** A focus handback owed to the conversation when its target is ready: the
   * replacing branch's box attaches either side of this component's effects,
   * so the handback waits for whichever box that branch has. */
  let handback = $state(false);
  $effect(() => {
    if (!followFocused) return;
    if (!followShown) {
      followFocused = false;
      handback = true;
    }
  });
  $effect(() => {
    if (!handback) return;
    // The list branch owns the scroller; a branch without a list owns its
    // hold box.
    const target = rows.length > 0 ? viewport : holdBox;
    if (target === null) return;
    handback = false;
    target.focus();
  });
  $effect(() => {
    if (retrying || !retryFocusOwed) return;
    retryFocusOwed = false;
    const node = holdBox;
    if (node === null) return;
    const active = document.activeElement;
    if (active !== null && active !== document.body && !node.contains(active)) return;
    const retry = [...node.querySelectorAll<HTMLButtonElement>('button')].find(
      (button) => button.textContent?.trim() === 'Retry' && !button.disabled,
    );
    retry?.focus();
  });

  /** Stop the glide in flight, if any, without touching where it reached. */
  function stopGlide(): void {
    if (glideStop !== null) glideStop();
    glideStop = null;
    glideTarget = null;
  }

  /**
   * Glide the viewport to `target`, a foot of `reachable`, and settle the
   * landing when it arrives.
   *
   * **`target` is the CLAMPED destination**, the browser's own maximum, not
   * the raw `scrollHeight` the instant write asks for: a tween aimed at the
   * raw end overshoots the clamp on its first frames, and the read-back then
   * differs from the requested value by the whole viewport - which the scroll
   * handler reads as a foreign move and cancels the glide.
   *
   * **The completion owns everything the instant write's read-back owns**:
   * where the reader ended, whether that is the foot, the pin's own echo
   * token, and the place a landed foot gives up. A glide already heading for
   * the same target is left alone - the frames a stream delivers retarget it
   * only when the foot actually moved.
   */
  function startGlide(target: number, reachable: number): void {
    const box = viewport;
    if (box === null) return;
    if (glideStop !== null && glideTarget === target) return;
    stopGlide();
    glideTarget = target;
    glideAt = box.scrollTop;
    /** The offset the last glide write found, so a write that moved is known. */
    let before = box.scrollTop;
    glideStop = glideToward(
      {
        get scrollTop(): number {
          return box.scrollTop;
        },
        set scrollTop(value: number) {
          before = box.scrollTop;
          box.scrollTop = value;
          // **What the browser LANDED, not what was asked for.** A write can
          // clamp; the scroll event this write comes back as carries the
          // landed offset, so the guard that compares the two has to hold the
          // same number or it reads the glide's own frame as a foreign move.
          glideAt = box.scrollTop;
        },
      },
      target,
      () => {
        glideStop = null;
        glideTarget = null;
        const landed = box.scrollTop;
        placed = landed;
        // **The end this landing answers to is the one it can reach NOW.**
        // A glide runs for a few frames and the column can move under it: a
        // row corrects itself shorter, and the browser clamps the tween's
        // frames to the foot that leaves. Read against the end the glide was
        // aimed at, that landing is short of a foot that no longer exists -
        // so a following reader standing on the very last pixel is parked
        // there, and nothing pins again until their own hand or the way back.
        // `reachable` still bounds the landing where the list lags the
        // element (the pin holds at the measured end by design).
        const height = box.scrollHeight;
        const room = box.clientHeight;
        const max = height - room;
        const at = landed >= Math.min(reachable, max) - FOOT_QUANTUM;
        // **The landing writes the layout it left**, so the next event is
        // read against it rather than a pair from before the pin - and that
        // holds even for the echo, which has not been delivered yet when a
        // scroll can already follow the write.
        lastSeen = { content: height, room };
        // **Only a write that moved comes back as an event.** A tween whose
        // last frame lands on the value the frame before it already wrote
        // must not arm the token: no echo is coming, and the next event would
        // be read as one.
        if (landed !== before) pinEcho = { at: landed, foot: at, height, room };
        footHeld = at;
        // A pin that lands at the foot is the reader leaving their place, the
        // same rule the instant landing keeps.
        if (at) {
          anchor = null;
          rememberPlace();
        }
      },
    );
  }

  /** How many layout passes the observer has already put a parked reader back for. */
  let restored = 0;
  /**
   * The signature of the keys above the anchor that a parked pass has PAID
   * for: the restore has run against this order, so only a change to it owes
   * another pass.
   *
   * **Stamped when the pass runs, never when it is scheduled** (#1734's fix
   * round): the effect's teardown cancels a pending rAF on every re-run, and
   * a second publish landing before the paint is ordinary - so a stamp at
   * schedule time would drop the restore with the cancel, and the next run
   * would find the debt already paid and never re-arm. Held here, the cancel
   * leaves the debt standing.
   */
  let owed: string | null = null;
  /**
   * Whether the last restore could not place the reader at all.
   *
   * **A debt needs paying even when its signature is already stamped.** The
   * anchor row can be gone with no row holding the viewport's top edge - a
   * layout between states, or a capture run before the rows measured - and
   * `owed` alone would read that as "this order is paid", so no later publish
   * would try again. Cleared by any capture or restore that lands.
   */
  let owedUnplaced = false;
  /** The tick a settling compensation waits on, held so a later one can replace it. */
  let timer: ReturnType<typeof setTimeout> | null = null;

  /**
   * Whether the list is holding the reader by a prepend's own compensation,
   * which is what the column's passes stand aside for.
   */
  const compensating = $derived(outstanding > 0 || settling);
  /**
   * Whether a newest-page ask for a refused conversation is in flight: the
   * column's own count of its retry presses, or a newest-page ask the
   * conversation issued on its own (a reopen's return read, a
   * `snapshot_push` fault's read). The Retry control is disabled and draws
   * its working line while one is out.
   */
  const retrying = $derived(outstanding > 0 || held.newestAskInFlight);

  /**
   * Whether the change that built this list moved its head, which is the only
   * change it may compensate for. The why is `movedHead` in `conversation.ts`;
   * this is only the read.
   */
  const shift = $derived(headMoved(held.turns));
  /** The seat's measured turn heights, held on the connection so they survive switches. */
  const rowSizes = $derived(turnSizesFor(connection, shownSeat));
  /** The seat's measured item heights by row key, for the list's cache seed. */
  const rowHeights = $derived(rowHeightsFor(connection, shownSeat));
  /**
   * The cache seed for the current list mount, built once per list key.
   *
   * **`virtua` reads `cache` once at mount**, so rebuilding the per-row array
   * and map lookups on every conversation publish is waste. The key is the
   * list's own (`shownSeat` and `listEpoch`); the rows and heights are read
   * untracked only when that key changes.
   */
  let seedKey: string | null = null;
  let listSeed: [number[], number] = [[], ROW_ESTIMATE_PX];
  function cacheSeedFor(key: string): [number[], number] {
    if (seedKey === key) return listSeed;
    seedKey = key;
    listSeed = seedSizes(
      untrack(() => rows),
      untrack(() => rowHeights),
      ROW_ESTIMATE_PX,
    );
    return listSeed;
  }
  // **A list that leaves the template and comes back is a new mount under the
  // same key.** A conversation replacement, `/new` or `/resume`, or an empty or
  // refused round-trip empties the record, so the template draws its state
  // branch instead of the list; `shownSeat` and `listEpoch` are unchanged when
  // the list returns. `virtua` reads the cache once at mount, so a remount
  // handed the previous mount's array would lay its rows out at the old
  // heights by index until each reports. Clearing the memo while the list is
  // off screen makes the remount rebuild the seed from the rows it draws now;
  // a publish inside one live mount leaves the key and the seed alone.
  $effect(() => {
    if (held === NOTHING || !held.loaded || rows.length === 0) seedKey = null;
  });
  // The measured heights belong to the turns this conversation holds.
  // **Not before the arriving seat's conversation is handed over.** On a
  // mount or remount the first effect flush runs while `held` is still
  // `NOTHING`; pruning against that empty record would forget the seat's
  // measurements before the kept conversation lands and defeat the cache seed.
  // **A cheap signature decides whether to prune at all.** Trim, append, fold
  // and a seat switch all move the seat, count or an edge key, so a publish
  // that leaves the turn key list as it was spends no Map scan. The Map is
  // iterated directly: deleting a key during Map iteration is defined.
  let prunedTurnsSig: string | null = null;
  $effect(() => {
    if (held === NOTHING || !held.loaded) return;
    const first = held.turns[0]?.key ?? '';
    const last = held.turns[held.turns.length - 1]?.key ?? '';
    const sig = `${shownSeat}|${held.turns.length}|${first}|${last}`;
    if (sig === prunedTurnsSig) return;
    prunedTurnsSig = sig;
    rowSizes.prune(held.turns.map((turn) => turn.key));
  });
  // The measured item heights belong to the rows this conversation holds.
  // **A cheap signature decides whether to rebuild the kept set.** Trim,
  // append, fold/split and a seat switch all move the seat, count or an edge
  // key, so a publish that leaves the row key list as it was spends no Set
  // allocation. The Map is iterated directly: deleting a key during Map
  // iteration is defined.
  let prunedSig: string | null = null;
  $effect(() => {
    if (held === NOTHING || !held.loaded) return;
    if (rowHeights.size === 0) return;
    const first = rows[0]?.key ?? '';
    const last = rows[rows.length - 1]?.key ?? '';
    const sig = `${shownSeat}|${rows.length}|${first}|${last}`;
    if (sig === prunedSig) return;
    prunedSig = sig;
    const kept = new Set(rows.map((row) => row.key));
    for (const key of rowHeights.keys()) if (!kept.has(key)) rowHeights.delete(key);
  });

  /**
   * Whether a press on the scrollbar is still held down.
   *
   * The press arms the token for `READER_WINDOW_MS`, and a reader who presses
   * the thumb, aims for a second and only then drags would get nothing from
   * it - a drag fires no second pointerdown to re-arm (measured: a real drag
   * in Chromium and in WebKit delivers pointerdown and pointerup and NO moves
   * between them). So the press also sets this hold, the window's own
   * pointerup/pointercancel clears it - the pair the drag does deliver - and
   * while it is set the hand counts whatever the clock says.
   */
  let readerHeld = false;

  /** Whether the events arriving are the reader's own, made moments ago. */
  function readerMoved(): boolean {
    if (readerHeld) return true;
    const seen = readerAt;
    return seen !== null && performance.now() - seen < READER_WINDOW_MS;
  }

  /** Whether the reader's own input, moments ago, was heading toward the foot. */
  function aimedAtFoot(): boolean {
    const seen = aimedAt;
    return seen !== null && performance.now() - seen < READER_WINDOW_MS;
  }

  /**
   * The list's viewport, taken as an attachment.
   *
   * The list spreads what it does not recognise onto the element that
   * scrolls, so this is that element rather than a second wrapper: `.conv` is
   * the thing the sheet gives its padding and its scrollbar to, and it is the
   * one whose `scrollHeight` is the foot the reader is pinned to.
   *
   * **And it is watched, with its content**, because a size change is the one
   * thing that moves the foot with no frame and no scroll behind it: the rows
   * are laid out and re-measured after this column's own effects have run, so
   * the first pin of a page can land before there is anything to scroll, and a
   * row that grows minutes later moves the foot again with nothing to re-pin.
   *
   * The same event is the other re-arm the view this client replaced had: its
   * clamp re-engaged the follow whenever the content fit under the reader - a
   * window made large enough, a page that shrank - and a reader parked at what
   * is now the very end is at the end, whether or not anything scrolled to say
   * so.
   */
  /**
   * Whether the turn `key` names is held right now.
   *
   * **Read at measurement time, not captured with the row.** The attachment
   * does not re-run when the fold hands the column a new turn object, so a
   * held row's own closure still carries the turn it mounted with - which is
   * a `held: false` for a row that is held now.
   */
  function turnIsHeld(key: string): boolean {
    return held.turns.some((turn) => turn.key === key && turn.held === true);
  }

  /**
   * Record what a turn's row measures, so a row the send's pull-and-return
   * keeps mounted holds its own space while it draws nothing (#1890).
   *
   * **The item's key is what `rowHeights` keeps the measured height under**:
   * `rowKey` is `row.key` - the turn's key for a whole row or its head part,
   * and `turn#...` for each later part - so every item a split turn draws has
   * its own entry for the list's cache seed. **`key` is the turn's**, and only
   * the foot writes it into `rowSizes`.
   *
   * **`foot` is what a tall turn reports, now that it is not one row.** A turn
   * taken apart draws as several items and only its last one is where the turn
   * ends, so the height kept under the turn's key is that last slice's - and
   * a whole turn's is its own. The reserve a held row comes back at, the
   * page's median and the follow's height term all still read one number per
   * turn, and the one that moves as a live turn grows is the foot's slice.
   */
  function measureTurn(node: HTMLElement, rowKey: string, key: string, foot: boolean): () => void {
    const heights = rowHeights;
    const sizes = rowSizes;
    const observer = new ResizeObserver((entries) => {
      for (const entry of entries) {
        const height = entry.contentRect.height;
        if (height > 0) heights.set(rowKey, height);
        if (foot) sizes.remember(key, height);
        // **The open's painted mark is the first row with a box** (#2733,
        // #2752). The drawn mark is the model and lands before this flush's
        // DOM exists, so only this one can say when a reader first had a row
        // to look at. The probe keeps one per open, so a list that reports
        // every row it measures writes one record in total.
        //
        // **A held row is a box with nothing in it** (#2754 review): it keeps
        // its wrapper mounted and reserves a height while it draws nothing,
        // so it is skipped rather than read as the reader's first row. The
        // lookup runs only until this open has its mark.
        if (!paintNoted && height > 0 && !turnIsHeld(key)) {
          paintNoted = true;
          notePainted();
        }
      }
      // **The row's own report wakes the fill.** A landing's rows measure
      // AFTER the size watcher's batch has already read them as unmeasured,
      // and a row that measures at the list's estimate leaves the content
      // height where it was - so no second watcher batch comes, and without
      // this nothing asks the page above (#2411).
      fillFittingRoom();
    });
    observer.observe(node);
    return () => observer.disconnect();
  }

  function scrollViewport(node: HTMLElement): () => void {
    viewportKey = untrack(() => listKey);
    viewport = node;
    // Programmatic focus target for the follow circle's handback: WebKit does
    // not focus a plain scroll container, and -1 keeps this element out of
    // the Tab sequence where the browser would otherwise make it a stop.
    node.tabIndex = -1;
    viewHeight = node.clientHeight;
    const holder = node.closest<HTMLElement>('.conv-body');
    boxHeight = holder === null ? null : holder.clientHeight;
    bandHeight = holder === null ? 0 : node.offsetTop;
    padTop = Number.parseFloat(getComputedStyle(node).paddingTop) || 0;
    // A token armed against a previous viewport must not eat this one's first event.
    pinEcho = null;
    // A fresh list mounts at its start and opens following, so its first pin
    // is the column putting the reader at the foot rather than an arrival
    // moving one. A return's list is placed by its restore before any pin can
    // move it. **Unless the reader holds a place**: a replacement reloads the
    // conversation with the same occupant, the list remounts, and the anchor
    // is what the loaded page must be held to - not the new element's start.
    footHeld = anchor === null;
    // **This mount is its own layout.** Whatever order the last element was
    // paid for says nothing about this one, so a parked reader is owed a pass.
    owed = null;
    owedUnplaced = anchor !== null;
    // **The offset a pin last wrote belonged to the element that is gone.**
    // `land()` reads a non-null `placed` as "a following column, hold at the
    // model's foot"; on a mount that is the wrong answer - the model lags the
    // rows already in the new element, and holding there lands the reader
    // above the conversation and walks them down as the measurement catches
    // up (the maintainer's "starts somewhere up and then scrolls down"). A same-id
    // re-spawn reloads the record and mounts a new list without a switch, so
    // the open's own write is the one that must place the reader.
    placed = null;
    // **And the settle belongs to this mount, not the one that is gone.** A
    // remount re-opens the walk `placed` above is cleared for, one pass
    // later: the first pin places, and the next holds at the lagging model
    // unless the settle is cleared with it.
    openPlaced = false;
    // The sizes and the last event belong to the element a previous conversation scrolled.
    lastSeen = { content: 0, room: 0 };
    movedFrom = 0;
    // The reader's own input, and the only evidence of a hand the column has:
    // scroll events carry no source, so the gesture has to be heard separately.
    // The UP-capable kinds are the disarm's - a gesture that cannot move the
    // reader up cannot have moved them up (the view this client replaced
    // disarmed on an up-scroll alone). The DOWN-capable kinds are the arm's:
    // a reader heading for the foot lands there through a clamp whose offset
    // never rose. A touch and a press on the scrollbar arm whole: neither
    // carries a direction.
    // **A hand on the column takes the viewport from the glide.** The reader's
    // own gesture wins over the finish the follow was making: the glide is
    // the column moving on their behalf, and they are moving themselves now.
    const arm = () => {
      stopGlide();
      // **The reader's own hand gives up a place a restore kept.** The latch
      // exists so a give-up's landing does not delete the place; from the
      // reader's next gesture on, the foot is theirs to give it up at.
      placeKept = false;
      // **A gesture that stops a glide leaves the reader where it reached.**
      // `placed` is the offset the disarm compares against, and a glide's
      // completion is the only other write on that path; a stale foot from
      // before a growth would let a small up-scroll during a stream fail the
      // disarm, and the next growth would carry the reader back (#1673).
      if (viewport !== null) placed = viewport.scrollTop;
      readerAt = performance.now();
    };
    const aim = () => {
      stopGlide();
      // **The reader's own hand gives up a place a restore kept.**
      placeKept = false;
      // **The down gesture leaves `placed` alone.** Only an upward event can
      // disarm, and every one of those is an up gesture that runs `arm`
      // first - so a write here decided nothing a test could see, and the
      // disarm's own comparison stays the one the last gesture or pin set.
      aimedAt = performance.now();
    };
    const onWheel = (event: WheelEvent) => {
      if (event.deltaY < 0) arm();
      else if (event.deltaY > 0) aim();
    };
    const onKey = (event: KeyboardEvent) => {
      if (SCROLL_UP_KEYS.has(event.key) || (event.key === ' ' && event.shiftKey)) arm();
      else if (SCROLL_DOWN_KEYS.has(event.key) || event.key === ' ') aim();
    };
    /**
     * **The press that starts a scrollbar drag, which has no wheel to hear.**
     * A drag fires neither a wheel nor a touch, so its moves were read only
     * past `DISARM_SLACK` above the pin's landing - and while the follow is
     * on, the pin re-writes the foot on every arriving update, so a drag had
     * to out-run the pin before the disarm could land (the maintainer, 2026-10-16: "I
     * have to make an effort to actually move it up, and it is still fighting
     * me"). The press lands on the pane's own box - a scrollbar is not a row,
     * and no row covers the gutter - so the hand is heard where the drag
     * begins, and the disarm takes at any distance like a wheel's.
     *
     * **The offset is the second clause because the target alone is not
     * enough.** While `virtua` is scrolling it sets `pointer-events: none` on
     * the content container for 150ms after the last scroll, so a press on a
     * ROW then falls through and fires with the pane as its target - which
     * would arm the token for a click on the conversation. Measured with real
     * input on the live seat: a scrollbar press reads an offset past
     * `clientWidth` (854 against 850 in Chromium, 934 against 930 in WebKit),
     * the pane's own padding strip reads under it (846, 926), and the
     * fall-through press reads under it too (200, and 199 in WebKit, where
     * the press still found the row).
     */
    const onPress = (event: PointerEvent) => {
      if (event.target === node && event.offsetX >= node.clientWidth) {
        arm();
        readerHeld = true;
      }
    };
    /**
     * The release, which the drag does deliver, gives the hand back.
     *
     * **And so does losing the window**, because a release outside the app
     * never arrives: the pointerup belongs to whatever took the pointer, and
     * without a fallback the hold would stand for the life of the seat - which
     * is the one state this flag can get stuck in and is invisible on screen.
     * The old 250ms token self-healed; this cannot, so every exit clears it.
     */
    const onRelease = () => {
      readerHeld = false;
    };
    node.addEventListener('wheel', onWheel, { passive: true });
    node.addEventListener('touchstart', arm, { passive: true });
    node.addEventListener('touchmove', arm, { passive: true });
    node.addEventListener('keydown', onKey);
    node.addEventListener('pointerdown', onPress);
    // Window-level, because the drag's pointerup lands on the window when the
    // pointer has left the pane - and a hold with no release would count every
    // later nudge as the reader's.
    window.addEventListener('pointerup', onRelease);
    window.addEventListener('pointercancel', onRelease);
    // The release that never arrives, for the press let go outside the app.
    window.addEventListener('blur', onRelease);
    const content = node.firstElementChild;
    const watcher = new ResizeObserver(() => {
      viewHeight = node.clientHeight;
      const holder = node.closest<HTMLElement>('.conv-body');
      boxHeight = holder === null ? null : holder.clientHeight;
      bandHeight = holder === null ? 0 : node.offsetTop;
      // **A returning list has not measured when this first arrives**: the
      // delivery can report an estimate that fits while the drawn rows
      // overflow, and a re-arm here would carry the reader to the foot under
      // the restore's own scroll. The restore's placer owns the entry until it
      // lands, and a list with no viewport has no fit to read (#2825).
      if (restoring === null && list !== null && list.getViewportSize() > 0 && holdsEverything()) {
        // Nothing is left to scroll, so the end is where the reader is
        // sitting, whether or not an event came to say so.
        footHeld = true;
        working?.following(true);
        anchor = null;
        rememberPlace();
      }
      // The layout has settled, so the reach ask may have no scroll to ride
      // (#2139). **The fit itself is read inside `fillFittingRoom` and not
      // here**: the empty page's beat reaches that function on its own timer,
      // without passing this wrapper, so a guard only here would let a column
      // that overflowed during the beat ask a page it does not need.
      fillFittingRoom();
      // **A follow that cannot pin is a parked reader too.** The flag can be
      // on while the column holds position, and that reader's row still moves
      // under them - so the pin's own condition decides which pass runs.
      if (held.following && pinning()) land();
      // A reader away from the foot has a place of their own, and a size change
      // is one of the two ways it moves under them. **Not while the prepend
      // compensation is on**, same as the effect's own pass: that path holds
      // the reader by the list's own compensation as older turns arrive above
      // them, and two hands on the scroll is one too many.
      else if (!compensating) {
        restored += 1;
        restoreAnchor();
      }
      // **A size change is also the retry** (#2825): a pane that had no room,
      // or a list whose measure landed after the last check, is asked again
      // now that the element has one.
      scheduleMeasureCheck();
    });
    watcher.observe(node);
    if (content !== null) watcher.observe(content);
    if (holder !== null) watcher.observe(holder);
    // **Rows enter here, once per key.** The observer is on the scroller
    // rather than on the newest turn's wrapper because the wrapper itself is
    // re-created with the list's window; a key already in `arrived` is a row
    // the reader has seen, whoever draws it again.
    /** Rows waiting for their first paint before they enter. */
    const pending: HTMLElement[] = [];
    let pendingFrame: number | null = null;
    const arrivals = new MutationObserver((records) => {
      // **A turn still being written takes arrivals.** `live` alone is not
      // that state: a seat opened mid-flight has its newest row from a page
      // (`live: false`, `running: true`) and frames join it, and those rows
      // are arrivals too - `beingWritten` is what decides that frames still
      // join it. The bar asks `inFlight`, which weighs the record as well.
      const turn = untrack(() => newestTurn);
      if (turn === null || !beingWritten(turn)) return;
      const at = turn.key;
      for (const record of records) {
        for (const added of record.addedNodes) {
          if (!(added instanceof Element)) continue;
          const keys = keysIn(added, at);
          if (keys.length === 0) continue;
          // **Every key is recorded, only the outermost row is entered.** A
          // call bundled inside a new unit enters with the unit, and its own
          // key still has to be known so a later re-create of that leaf does
          // not replay.
          const entering = rowsIn(added).filter((row) => {
            const key = row.getAttribute('data-k');
            if (key === null || hasArrived(at, key)) return false;
            // **A run is keyed by its head, which a fold rebuild can move.**
            // A stop drawn alone resolves once its launch's page lands and the
            // fold drops that head row; the rebuilt run takes the next row's
            // key, and its rows were all shown already - so it is a move, not
            // an arrival.
            const inside = [...row.querySelectorAll('[data-k]')];
            return !(
              inside.length > 0 &&
              inside.every((inner) => hasArrived(at, inner.getAttribute('data-k') ?? ''))
            );
          });
          for (const key of keys) recordArrival(at, key);
          for (const row of entering) pending.push(row);
        }
      }
      // **A row pulled back into the queue before it paints never enters.**
      // A prompt sent during a turn draws its row and the queue retracts it a
      // frame or two later; the rise in between reads as a gap over a row that
      // is already leaving.
      if (pending.length > 0 && pendingFrame === null) {
        pendingFrame = requestAnimationFrame(() => {
          pendingFrame = null;
          for (const row of pending.splice(0)) if (row.isConnected) enter(row);
        });
      }
    });
    arrivals.observe(node, { childList: true, subtree: true });
    return () => {
      arrivals.disconnect();
      watcher.disconnect();
      node.removeEventListener('wheel', onWheel);
      node.removeEventListener('touchstart', arm);
      node.removeEventListener('touchmove', arm);
      node.removeEventListener('keydown', onKey);
      node.removeEventListener('pointerdown', onPress);
      window.removeEventListener('pointerup', onRelease);
      window.removeEventListener('pointercancel', onRelease);
      window.removeEventListener('blur', onRelease);
      // **A hold does not outlive its attachment.** The list unmounts mid-drag
      // - an empty or unloaded conversation draws no list - and the release
      // that would have cleared the flag lands after the listener is gone.
      readerHeld = false;
      // A glide aimed at the element that is going must not write into it.
      stopGlide();
      viewport = null;
      viewportKey = null;
      viewHeight = null;
      boxHeight = null;
      bandHeight = 0;
    };
  }

  /** The drawn rows' boxes, measured one at a time as the scan asks for them. */
  function* drawnBoxes(): Generator<RowBox> {
    if (viewport === null) return;
    for (const row of viewport.querySelectorAll('[data-k]')) {
      const box = row.getBoundingClientRect();
      yield { key: row.getAttribute('data-k') ?? '', top: box.top, bottom: box.bottom };
    }
  }

  /**
   * Hold the row the reader's top edge is on, which is what their place means,
   * answering whether a row could be held.
   *
   * **No row at the top edge is not a place** - the column can be between
   * layouts, or the reader below everything drawn - so a capture that finds
   * none leaves the old anchor standing and says so, which is what lets the
   * pass retry.
   *
   * **The debt is the caller's.** A capture from the reader's own move
   * settles it where it is taken (`owed = null` at those call sites); a
   * capture inside a restore pass is followed by that pass's own stamp, so
   * clearing it here would be overwritten and would lie to the reader of
   * this function.
   */
  function captureAnchor(): boolean {
    // A return is still placing its reader: the top of the window it is
    // scrolling to is not where they were.
    if (restoring !== null) return false;
    if (viewport === null) {
      owedUnplaced = true;
      return false;
    }
    // **The row under the edge, not merely one below it.** A jump can outrun
    // the list's window: every drawn row then sits below the top edge, and
    // the first of them is no place at all (`heldRow` carries the rule).
    const landed = heldRow(
      drawnBoxes(),
      viewport.getBoundingClientRect().top,
      viewport.clientHeight,
    );
    if (landed === null) {
      owedUnplaced = true;
      return false;
    }
    anchor = landed;
    owedUnplaced = false;
    rememberPlace();
    return true;
  }

  /**
   * Take the reader's place again once the list has re-windowed for a jump.
   *
   * **The layout has to agree with itself before the place is written.** A
   * jump's first frames are the list correcting its estimates: a row under the
   * top edge for one frame and gone the next was never the reader's place.
   * Bounded, and only while the reader is still parked - a capture that never
   * settles leaves the anchor it had rather than writing one from rows the
   * jump left behind.
   */
  let captureFrame: number | null = null;
  function retryCapture(): void {
    if (captureFrame !== null) return;
    let tries = 0;
    /** The row the last frame held, waiting for the next to agree with it. */
    let pending: Anchor | null = null;
    const step = (): void => {
      captureFrame = null;
      if (held.following || restoring !== null) return;
      if (tries >= CAPTURE_FRAMES) {
        // **A capture that never settled is given up, not left standing.**
        // The anchor it still holds names the rows the jump left behind, and
        // the next parked pass would restore the reader to it - undoing the
        // jump they made. Clearing it makes their next move capture afresh;
        // the log carries the give-up because a stale anchor is otherwise
        // silent.
        const view = viewport;
        anchor = null;
        owedUnplaced = false;
        owed = null;
        rememberPlace();
        noteScrollMove({
          from: view?.scrollTop ?? 0,
          to: view?.scrollTop ?? 0,
          height: view?.scrollHeight ?? 0,
          room: view?.clientHeight ?? 0,
          shrank: false,
          rose: false,
          foot: atFoot(),
          reader: false,
          aimed: false,
          restore_owed: false,
          pin: false,
          name: 'capture-gave-up',
        });
        return;
      }
      tries += 1;
      const view = viewport;
      if (view === null) return;
      const at = heldRow(drawnBoxes(), view.getBoundingClientRect().top, view.clientHeight);
      if (at === null) {
        pending = null;
      } else if (
        pending !== null &&
        pending.key === at.key &&
        Math.abs(pending.into - at.into) <= 1
      ) {
        anchor = at;
        owedUnplaced = false;
        rememberPlace();
        owed = null;
        return;
      } else {
        pending = at;
      }
      captureFrame = requestAnimationFrame(step);
    };
    captureFrame = requestAnimationFrame(step);
  }

  /**
   * Whether `key` is a row of `turn`.
   *
   * **The row's key is the turn's own.** Rows draw `data-k` from `turn.key`
   * (`Turn.svelte`), and the page name the fold keeps in `also` belongs to a
   * row it did NOT adopt - that name is never drawn, so it can never be a
   * place's anchor. The match is the turn's own key alone.
   */
  function turnHasRow(turn: HeldTurn, key: string): boolean {
    return key.startsWith(`${turn.key}:`);
  }

  /** The held turn a row key belongs to, through [`turnHasRow`]. */
  function turnFor(key: string): HeldTurn | undefined {
    return held.turns.find((turn) => turnHasRow(turn, key));
  }

  /**
   * Put the reader back on the row the anchor holds, wherever the layout moved
   * it to, answering whether the pass placed them somewhere.
   *
   * **A lookup that misses re-captures from the viewport** (#1834): the fold
   * can re-key a row in place, or take it away, and the reader's place is
   * still whichever row holds the viewport's top edge - which is also true of
   * a row that is merely outside the drawn window. A capture that finds no
   * row either is the one case a pass cannot pay, and its caller keeps the
   * debt so the next publish tries again.
   *
   * **The key is the turn's own plus the unit's**, which `Turn` writes, so the
   * lookup cannot land on a row of another turn: the fold names an id-less
   * frame `f<index>` within its own turn, and two turns can each carry one.
   */
  function restoreAnchor(): boolean {
    // The return's own placer owns the scroll until its row is drawn.
    if (restoring !== null) return true;
    const place = anchor;
    if (place === null || viewport === null) return true;
    const row = viewport.querySelector(`[data-k="${CSS.escape(place.key)}"]`);
    if (row === null) {
      // **A row the list has not drawn is not the reader's place.** The turn
      // may be outside the drawn window, where the viewport's top edge belongs
      // to whatever happens to be there - a capture from it would move the
      // reader's place to a row they never chose. Only a turn the list has
      // DRAWN but a row it no longer carries is the re-key a capture heals.
      const turn = held.turns.find((one) => turnHasRow(one, place.key));
      // **A turn that folds to zero rows has no list item at all now.** Its
      // row is gone with the turn, not waiting in an undrawn window, so the
      // place re-captures from the viewport like any other row taken away.
      if (turn !== undefined && firstRowOf(rows, turn.key) < 0) return captureAnchor();
      const drawn =
        turn !== undefined && viewport.querySelector(`[data-t="${CSS.escape(turn.key)}"]`) !== null;
      if (!drawn) {
        owedUnplaced = true;
        return false;
      }
      return captureAnchor();
    }
    const box = viewport.getBoundingClientRect();
    const top = row.getBoundingClientRect().top - box.top + viewport.scrollTop;
    const want = anchoredScroll(place, top);
    // **Exact, not to the nearest pixel.** A device pixel ratio above 1 draws
    // and scrolls in fractions, so a half-pixel drift is a real move of the
    // words under the reader's eye; the guard is only what stops a write of
    // the value the element already holds.
    if (Math.abs(want - viewport.scrollTop) > 0.001) {
      const was = viewport.scrollTop;
      viewport.scrollTop = want;
      // **The write's own echo is the place's, not the reader's.** A short
      // element - a returning mount before its big turn measures - clamps the
      // write to its end, and that offset reads as the foot; without the
      // token the handler re-arms the follow over the place being restored and
      // deletes it. The land path arms this the same way, from the read-back
      // because a write can clamp and only the read-back knows where it landed.
      if (viewport.scrollTop !== was) {
        const height = viewport.scrollHeight;
        const room = viewport.clientHeight;
        pinEcho = {
          at: viewport.scrollTop,
          foot: viewport.scrollTop >= height - room - FOOT_NEAR,
          height,
          room,
        };
        // The write leaves this layout behind, echo or not (see the glide's
        // landing).
        lastSeen = { content: height, room };
      }
    }
    owedUnplaced = false;
    return true;
  }

  /**
   * Whether the reader sits at the very end of what the list holds.
   *
   * **The element's own clamp, not the list's reported size**: that is a model
   * - estimates for rows never drawn, a viewport unmeasured in the flush a pin
   * runs in - under which a reader the browser has clamped to the foot still
   * reads as short of it.
   */
  function atFoot(): boolean {
    return viewport !== null && viewport.scrollTop + viewport.clientHeight >= viewport.scrollHeight;
  }

  /**
   * Whether the column may pin the foot right now.
   *
   * **The reader stands at the end, or their own send or answer is carrying
   * them there.** The follow flag alone is not enough: it can be on while the
   * column holds a reader's position, and a pin in that state is the drift
   * this rule exists to stop.
   */
  function pinning(): boolean {
    return footHeld || held.send_armed;
  }

  /**
   * Whether the whole conversation fits, which is the only size change that
   * re-arms the follow.
   *
   * **A size change is not the reader moving**, and the column's height is not
   * only the conversation's: the composer below it changes shape - a dictation
   * row appearing, its panel closing - and a reader a little way up measures as
   * being at the very end once the column has taken the room, because they are
   * at the end of what now fits. That arithmetic is right and the conclusion is
   * wrong: the end is not where they put themselves. What is left is the case
   * this arm exists for, where nothing is left to scroll and being at the end
   * is not a position anyone chose.
   */
  function holdsEverything(): boolean {
    return viewport !== null && viewport.scrollHeight <= viewport.clientHeight;
  }

  /**
   * Settle the held window on the newest page where the reader has reached the
   * foot or a page has landed under them.
   *
   * **The trim is bounded by the row at the viewport's top edge**, so nothing
   * the reader can see goes: a fitting column's top row is row 0, which makes
   * the trim a no-op there without a second guard.
   */
  function settleWindow(): void {
    // **The budget is decided from the record, before any layout read**: a
    // frame lands many times a second and a scroll height read per frame is
    // the cost #1710 removed. Only a held set over the window pays one.
    if (held.bytes <= HISTORY_WINDOW_BYTES) return;
    // The list answers an ITEM, which is a turn except where a tall turn has
    // been taken apart: the item names its own turn either way.
    const at = viewport === null || list === null ? null : list.findItemIndex(viewport.scrollTop);
    working?.trim(at === null ? null : (rows[at]?.turn.key ?? null));
  }

  $effect(() => {
    const which = seat;
    const open = connection;
    const store = conversations();
    const { kept, live } = store;
    // Record the visit first: the LRU touches this seat and releases the
    // conversations beyond the held set before this seat's Chat is built.
    const evictedReturn = untrack(() => trackShown(open, which));
    let entry = untrack(() => live.get(which));
    /** Whether this run carries a conversation the column did not already hold. */
    let fresh = false;
    // A seat reopened on another connection is a different conversation, so the
    // one held goes with the socket that carried it.
    if (entry !== undefined && entry.connection !== open) {
      entry.stop();
      live.delete(which);
      kept.delete(which);
      entry = undefined;
    }
    if (entry === undefined) {
      const chat = new Chat(open, slot, evictedReturn);
      const stop = chat.start();
      entry = {
        connection: open,
        chat,
        stop,
      };
      live.set(which, entry);
      fresh = true;
    }
    working = entry.chat;
    // **Every held conversation folds; only the shown one draws.** A seat
    // inside the eight-seat working set folds every frame it receives
    // wherever it is (the seat's own subscription is the client's and
    // outlives the page - the maintainer, 2026-10-25), so its state never
    // falls behind; a seat evicted from the set folds nothing until its
    // show rebuilds the Chat and asks one newest-page read.
    // Whether the seat is on screen decides only which value this column
    // renders. Written to the seat's own entry rather than straight to
    // `held`: a conversation held for a seat the reader has left must not
    // draw.
    entry.chat.showing();
    const unsubscribe = entry.chat.value.subscribe((value) => {
      kept.set(which, value);
      if (untrack(() => seat) === which) {
        // **Before the draw**, so a page-drawn turn is recorded as it arrives
        // rather than after its rows have landed. The stops are the incoming
        // record's, not the derived one's: `held` is still the outgoing
        // conversation's until the line below.
        firstSight(
          untrack(() => value.turns[value.turns.length - 1] ?? null),
          value.turns,
        );
        held = value;
      }
    });
    // The placement belonged to the conversation that is going, and the two
    // clauses are the two ways one goes. `fresh` is a conversation this run
    // opened: a seat's first visit, a seat re-opened on another connection, or
    // a seat returned to after its conversation was evicted from the held set.
    // The seat compare is a kept conversation - one this column still holds
    // from an earlier visit - coming back on screen with a placement measured
    // on the seat the reader just left, which left standing would be another
    // seat's number read as this view's own.
    //
    // **A re-run that changes neither is not a conversation change**, and the
    // placement is a fact about the reader's element rather than about the
    // read - so clearing it on every re-run is what let the landing's own pin
    // read as an un-pinned column and switch the follow off mid-open (measured
    // on the switch into the giant seat: the reader left 175,859px above the
    // foot).
    //
    // **A third way one goes is an occupant swap** (`session_replaced`). A
    // changed id resets the offset a successor's first pin must not inherit;
    // a same-id reload arms the reader's restore. The record empties either
    // way, and the landing that follows re-measures before any event reads
    // the old placement - except when a CHANGED id's page lands before a
    // render pass sees the emptied record, where the list stays mounted and
    // the swap effect below clears `placed` and the settle itself. A
    // same-id reload has no such signal: its page carries the same id, so a
    // coalesced publish is indistinguishable from an ordinary one, and it
    // relies on the mount clear alone.
    // **The same predicate is what a conversation OPEN is** (#2374): a first
    // visit, a seat reopened on another connection, a kept seat coming back on
    // screen, or a seat returning after its conversation was evicted from the
    // held set. Every way into a seat - a click, a deep link, a reload,
    // a reconnect, a palette move - passes through this effect, so the perf
    // log's open is marked from here rather than from a route change: a route
    // change alone is no conversation, and a board route must write nothing.
    const switched = fresh || which !== placedFor;
    if (switched) {
      // The arrival record belongs to the conversation that is going.
      arrived = {};
      seenTurn = {};
      placed = null;
      // **The badge belongs to the column, not the seat.** Its marker is a
      // turn key of the conversation that is going; reset here, so the
      // arriving seat arms its own marker before any of its turns land rather
      // than counting them from the first arrival.
      badgeFrom = null;
      badge = 0;
      // A kept place belonged to the conversation that is going.
      placeKept = false;
      // The painted mark belongs to the open that just started, not the one
      // that is going, so the column takes it again with the seat.
      paintNoted = false;
      // And so does the one forced re-measure (#2825): the list this open
      // mounts is its own, and a black one is its own to fix. A check still
      // waiting belongs to the seat that is going, so it is cancelled rather
      // than left to read the arriving seat's first frames as its failure.
      remeasured = false;
      if (checkFrame !== null) {
        cancelAnimationFrame(checkFrame);
        checkFrame = null;
      }
      // **A switch asks the arriving seat's list its own question** (#2830).
      // The column keeps one list across two seats that both hold rows, so
      // the measure is not re-run by a mount - and a range the last seat
      // froze would otherwise follow this one in.
      scheduleMeasureCheck();
      // A restore still on its way belongs to the seat that is going.
      if (restoreFrame !== null) {
        cancelAnimationFrame(restoreFrame);
        restoreFrame = null;
      }
      // And so does a capture still waiting for the layout to settle.
      if (captureFrame !== null) {
        cancelAnimationFrame(captureFrame);
        captureFrame = null;
      }
      restoring = null;
      restoreTries = 0;
      restoreCursor = null;
      clearRestoreWake();
      // A glide aimed at the seat that is going is the same debt.
      stopGlide();
      // The place a reader held was a row of the conversation that is going.
      anchor = null;
      // The occupant this column has seen belongs to the seat that is going
      // too, so the arriving seat's first id is an adoption, not a change.
      shownSession = null;
      // And so were the sizes and the last event, which read that element.
      lastSeen = { content: 0, room: 0 };
      movedFrom = 0;
      // **A conversation with a saved place opens at it; every other entry
      // follows the latest.** A place is the reader's row for the
      // conversation, wherever the entry came from - a document return, a
      // seat switch back, or a reconnect that built a new connection around
      // the same occupant. Two things are not that conversation's place: one
      // its claude session id has moved on from (`/new`, `/resume`), and one
      // whose row the conversation no longer holds (a compaction or a trim
      // ate it). The restore's own session comparison gives up a moved id a
      // frame later, and `Places.settle` has usually dropped it already; this
      // entry only has to keep the one that is still the conversation's.
      const arriving = untrack(() => kept.get(which));
      const turning = arriving?.turns ?? [];
      const place = places.of(which) ?? null;
      // **A conversation still loading may hold the row in the page on its
      // way**, so only a loaded one that lacks it is a stale place.
      const holdsRow = place !== null && turning.some((turn) => turnHasRow(turn, place.anchor.key));
      // **A place is kept while a read that may carry its row is owed or
      // older pages remain loadable**; it opens once the pages carrying its
      // row land. A held row restores and clears any give-up mark. A given-up
      // place is not reopened while absent; it is kept so a held row can still
      // win, and forgotten once a complete landed window lacks the row. The
      // book's session page carries the full rule.
      const owed = working?.readOwed() === true;
      const opensAtPlace =
        place !== null &&
        (holdsRow ||
          (!place.givenUp &&
            (evictedReturn ||
              arriving === undefined ||
              !arriving.loaded ||
              arriving.cursor !== null ||
              owed)));
      if (opensAtPlace && place !== null) {
        // A held row is present in the conversation now, so any give-up mark
        // from an exhausted restore is cleared and the place opens again.
        if (holdsRow) places.rearm(which);
        // A returning reader is parked where they left, not at the foot, so
        // the pin's own condition must not carry them down while the row is
        // being drawn back. The follow flag goes off with it, as it was when
        // the place was recorded.
        footHeld = false;
        restoring = place;
        restoreStarted = 0;
        restoreCursor = null;
        placeKept = false;
        working?.following(false);
      } else {
        // **A fresh open and a place the conversation has outlived land at the
        // latest**, so the reader is at the foot before the first pin rather
        // than an arrival moving them to one. **And so is the follow**: a
        // held conversation's follow flag was kept with it, and a rebuilt
        // conversation starts fresh, so an entry that did not take a place
        // must re-arm it. A place the conversation has outlived is dropped:
        // its row is gone, and a later entry must not reopen it. A given-up
        // place stays un-reopened while history remains loadable or a read is
        // owed, so a held row can still win on a later entry; a complete
        // landed window with nothing older to load and nothing owed forgets
        // it. The window is settled by the follow effect below, which runs on
        // the arriving conversation's own publish - this call would hand the
        // outgoing seat's row key to the incoming chat's trim.
        footHeld = true;
        working?.following(true);
        if (place !== null) {
          const complete =
            arriving !== undefined && arriving.loaded && arriving.cursor === null && !owed;
          if (!place.givenUp || complete) places.forget(which);
          // A kept given-up place is not deleted by this entry's foot pin: the
          // latch keeps `rememberPlace` from forgetting a place no anchor names.
          else placeKept = true;
        }
      }
      // **An entry places its reader; it does not travel to them.** The
      // mount's first passes correct the list's estimates, and holding or
      // gliding there walks the reader down the conversation. A switch that
      // keeps the list mounted runs no viewport attachment, so the settle is
      // cleared here as well; the shapes that remount a list clear it there.
      openPlaced = false;
      // **And so were the asks this column is holding.** They belong to the
      // conversation that is going, and their pages are not coming here.
      outstanding = 0;
      settling = false;
      // **And the hand is not this seat's.** A hold that outlived its press
      // belongs to the gesture that left; the one state this flag can get
      // stuck in is invisible on screen, and the time-token it replaced
      // self-healed in 250ms where this does not.
      readerHeld = false;
      aimedAt = null;
      // **A return holds the walk until its own draw has painted.** Two
      // frames, because a frame's callbacks run before its paint. A first
      // visit has no held row to protect, and a hidden page has no paint.
      const mine = (entered += 1);
      entering = !fresh && !cannotPaint();
      if (entering) {
        let deadline: ReturnType<typeof setTimeout> | null = null;
        const lift = (): void => {
          if (entered !== mine || !entering) return;
          entering = false;
          if (deadline !== null) clearTimeout(deadline);
          deadline = null;
          // **The lift pays both automatic triggers the hold refused as the
          // reader's return.** The fit, and the reach ask - that band is
          // serviced by no other ask, so the offset is read again here and the
          // page still owed. The reach ask here stays the reader's own pull
          // (`loadOlder`), not the fill's guarded ask, so a return into a
          // fitting column with a standing trim cut pays that cut once.
          // Whichever goes first, the other finds the ask in flight.
          if (viewport !== null && viewport.scrollTop < REACH) loadOlder(pageTurns());
          fillFittingRoom();
        };
        // **A throttled window produces no frames**, so the hold carries its
        // own deadline and cannot leave the fit waiting on a paint that is
        // not coming.
        deadline = setTimeout(lift, HOLD_MAX_MS);
        requestAnimationFrame(() => requestAnimationFrame(lift));
      }
    }
    placedFor = which;
    // The seat coming on screen is put there from what was kept, not from a
    // read, which is the whole point of holding it.
    const keptValue = untrack(() => kept.get(which)) ?? NOTHING;
    held = keptValue;
    heldSeat = which;
    if (switched) settledCount = untrack(() => keptValue.settledAsks);
    // **What the conversation already draws has already arrived.** A return
    // into a seat whose newest turn was built by frames would otherwise enter
    // every row of it at once, and the list renders its first items after the
    // attach, so only the model can say which rows those are. The facts are
    // the kept record's, which the derived `facts` has not caught up to yet.
    if (switched) {
      seedDrawn(
        untrack(() => keptValue.turns[keptValue.turns.length - 1] ?? null),
        pageFactsOf(keptValue.turns),
      );
    }
    // After `held`, so the open's own start and the conversation it names
    // land in one flush - the drawn mark below reads `held` and must never
    // time the seat that is going. The seat is handed over as the slot and
    // named by the log's own builder, so this column and a frame's surface
    // pair can never spell one seat two ways.
    if (switched) {
      noteConversationOpened(slot);
    }
    // Leaving the seat: its store notifications stop with its frames.
    return () => {
      unsubscribe();
    };
  });

  /**
   * The occupant changed under the column, which is a different conversation.
   *
   * **The column does not remount for a `/new` or a `/resume`**, so the row
   * the reader held and the parked state around it survive a swap that has
   * nothing to do with them; the successor opens at its latest, the way an
   * entry does. A replacement naming the SAME id is the conversation
   * reloading, and keeps both.
   */
  $effect(() => {
    const id = held.sessionId;
    if (id === null) return;
    const before = shownSession;
    shownSession = id;
    if (before === null) return;
    if (before === id) {
      // **`held` is reassigned on every publish, so this effect runs on every
      // frame and page.** Only the publish a REPLACEMENT leaves is the
      // record emptied: arming on any same-id run would re-open the return
      // placer over a live seat - freezing a parked reader's own scroll,
      // switching their own send off and resetting the restore's budget on
      // every frame. The emptied record has no loaded turns; an ordinary
      // publish has them.
      if (held.loaded || held.turns.length > 0) return;
      // **A replacement naming the same id is the conversation reloading**:
      // the record empties, the list remounts, and the reader is owed the row
      // they were parked on. That row can be an older turn the new list's
      // first window does not draw, so the restore is armed here - without
      // it the column opens at the top of the reloaded page while the stored
      // place says otherwise. A reader at the foot has no place, and the
      // mount's own foot pin lands them. A given-up place is not reopened by a
      // reload; a later entry whose window carries its row restores it and
      // clears the mark.
      const place = untrack(() => places.of(seat));
      if (place !== undefined) {
        if (!place.givenUp) {
          restoring = place;
          restoreStarted = 0;
          restoreCursor = null;
          placeKept = false;
          footHeld = false;
          working?.following(false);
        } else {
          // A given-up place is not reopened by the reload; the latch keeps
          // the reload's foot pin from forgetting it, so a later entry whose
          // window carries the row can still restore it.
          placeKept = true;
        }
      }
      return;
    }
    restoring = null;
    clearRestoreWake();
    anchor = null;
    placeKept = false;
    rememberPlace();
    footHeld = true;
    // **A successor's first pin is a first pin.** `placed` is the offset the
    // glide branch compares against, and the previous conversation's foot is
    // not this one's: leaving it set slides the new conversation in from the
    // old offset instead of landing at once (the book's "a first pin, a
    // switch's or a return's, lands at once"). The mount's clear is not
    // enough on its own - a page that lands before a render pass sees the
    // emptied record leaves the old list mounted - so the swap clears here
    // too, and the settle with it.
    placed = null;
    openPlaced = false;
    stopGlide();
    working?.following(true);
  });

  // A hold that outlived its column must not ask for a seat nothing draws.
  $effect(() => () => {
    entered += 1;
  });

  /**
   * The reader's place, kept per seat for a mount that outlives the column.
   *
   * **Written where the anchor moves, not from a publish.** The anchor is a
   * plain field and a reader who keeps scrolling while parked changes nothing
   * the fold publishes - `following(false)` on an already-off follow is the
   * same record - so a place written from an effect would stay at the first
   * nudge while the reader kept scrolling. A reader at the foot has no anchor
   * to hold, so a seat left at its foot has no place. A row of a conversation
   * this seat no longer holds is not this seat's place, so it is not written
   * over one.
   */
  function rememberPlace(): void {
    const here = anchor;
    if (here === null) {
      // **A give-up that keeps the place outlives its own landing.** The
      // reader is carried to the latest, whose pin echoes back through here
      // with no anchor; without this the landing deletes the very place the
      // give-up kept for the next return.
      if (placeKept) return;
      places.forget(seat);
      return;
    }
    placeKept = false;
    // The membership scan runs when the row changes, not on every pixel of a
    // scroll within the same one. Untracked, because a caller is an effect
    // whose pin must not re-run on the dependency this read would add.
    if (places.of(seat)?.anchor.key !== here.key) {
      const mine = untrack(() => held.turns.some((turn) => turnHasRow(turn, here.key)));
      if (!mine) return;
    }
    places.keep(
      seat,
      untrack(() => held.sessionId),
      here,
    );
  }

  function clearRestoreWake(): void {
    if (restoreWakeTimer !== null) {
      clearTimeout(restoreWakeTimer);
      restoreWakeTimer = null;
    }
  }

  /** Step the restore: place a held row, wait on a read, ask older, or give up. */
  function stepRestore(place: Place, handle: VListHandle): void {
    clearRestoreWake();
    if (held.turns.length === 0 || restoreFrame !== null) return;
    // **A conversation whose occupant has moved on is not this place's.**
    // The place is taken before the id is known on a fresh connection, so the
    // id that arrives is what confirms or drops it; the same check covers a
    // `/resume` landing under a return.
    const session = held.sessionId;
    if (session !== null && place.session !== null && session !== place.session) {
      giveUpRestore();
      return;
    }
    if (turnFor(place.anchor.key) === undefined) {
      // **A row outside the loaded window is not a row the conversation has
      // lost while a read is owed**: the read may carry the row and its
      // landing re-runs this effect, so wait without giving up or charging
      // the restore budget.
      if (working?.readOwed() === true) return;
      if (held.cursor !== null && held.loaded) {
        if (restoreCursor !== null) {
          const outcome = working?.takeOlderLanding() ?? null;
          if (
            outcome !== null &&
            outcome.before === restoreCursor &&
            outcome.result === 'repeated'
          ) {
            giveUpRestore(true, true);
            return;
          }
          // A failed read, a progress landing, a died ask (socket drop,
          // refusal, snapshot supersede) or another landing's outcome: clear
          // the mark and let the flow below retry from the cursor held now.
          restoreCursor = null;
        }
        // **Older pages remain loadable**: ask for the page above and wait for
        // the landing that re-runs this effect. **Only a restore ask spends
        // the budget.** A budget spent above the row keeps the place unmarked
        // so a later visit retries it.
        const spent = restoreStarted !== 0 && Date.now() - restoreStarted >= RESTORE_MS;
        if (spent) {
          giveUpRestore(true);
          return;
        }
        if (loadOlder(MORE_TURNS)) {
          // **Only an older ask arms the restore's outcome comparison.** A
          // standing cut's re-fetch goes out through `loadOlder` too but asks
          // for the newest page; it carries no cursor whose repeated outcome
          // could exhaust the restore, so the mark stays null and the restore
          // continues from that landing's own result.
          restoreCursor = working?.olderAskBefore() ?? null;
          if (restoreStarted === 0) restoreStarted = Date.now();
          return;
        }
        if (restoreStarted === 0) restoreStarted = Date.now();
        if (Date.now() - restoreStarted < RESTORE_MS) {
          // **The empty-page beat paces the retry.** A failed older read
          // leaves the cursor where it was and stamps when it may be asked
          // again; a quiet seat publishes nothing to re-run this effect, so
          // the restore wakes itself at the beat or at the budget's end.
          if (held.reaskAt !== null) {
            const until = Math.min(held.reaskAt, restoreStarted + RESTORE_MS);
            restoreWakeTimer = setTimeout(
              () => {
                restoreWakeTimer = null;
                const next = restoring;
                const nextHandle = list;
                if (next === null || nextHandle === null) return;
                stepRestore(next, nextHandle);
              },
              Math.max(0, until - Date.now()) + 1,
            );
          }
          return;
        }
      }
      // **No read is owed and nothing older is loadable**: the reader goes to
      // the latest. A complete landed window with no row forgets the place; a
      // budget give-up above keeps it unmarked.
      giveUpRestore(held.cursor !== null);
      return;
    }
    restoreStarted = Date.now();
    restoreCursor = null;
    restoreAsked = null;
    restoreList = null;
    restoreFrame = requestAnimationFrame(() => {
      // **The turn is read again in the frame it is scrolled in**: a prepend
      // can land between this schedule and its frame, and an index from the
      // earlier read would name a different turn.
      const turn = held.turns.find((one) => turnHasRow(one, place.anchor.key));
      if (turn === undefined) {
        giveUpRestore();
        return;
      }
      // The ITEM that draws the row, which a taken-apart turn's first item may
      // be tens of thousands of pixels above.
      const at = rowOfKey(rows, turn.key, place.anchor.key);
      if (at >= 0) {
        restoreAsked = at;
        restoreList = handle;
        handle.scrollToIndex(at, { align: 'start' });
      }
      restoreFrame = requestAnimationFrame(placeRestored);
    });
  }

  /** Take a returning reader back to the row their place names. */
  $effect(() => {
    const place = restoring;
    const handle = list;
    const turns = held.turns;
    if (place === null || handle === null || turns.length === 0 || restoreFrame !== null) return;
    stepRestore(place, handle);
  });

  /** Put the reader back on the row once its turn is drawn, or give it up. */
  function placeRestored(): void {
    restoreFrame = null;
    const place = restoring;
    if (place === null) return;
    if (viewport === null || held.following) {
      giveUpRestore();
      return;
    }
    if (viewport.querySelector(`[data-k="${CSS.escape(place.anchor.key)}"]`) !== null) {
      restoring = null;
      restoreTries = 0;
      restoreStarted = 0;
      restoreCursor = null;
      clearRestoreWake();
      places.rearm(seat);
      anchor = place.anchor;
      // **The place is taken in the frame its row is drawn.** A switch back
      // has no landing behind it to wake the parked pass, so waiting for the
      // next publish would leave the reader at the turn's start until one
      // came.
      restoreAnchor();
      return;
    }
    const turn = held.turns.find((one) => turnHasRow(one, place.anchor.key));
    // **The row not being drawn is not the row being gone, where the item that
    // draws it has not been drawn either.** After a jump the list lands on its
    // estimate and re-places itself as the items measure, and a turn taken
    // apart draws as several items of which the row's own is just one - so a
    // row in a later slice can be outside the drawn window for more than a
    // couple of frames. That state is waited out within the budget a whole
    // turn gets, asking again only when the item it names has moved or the
    // list was remounted under it.
    //
    // **The turn's own head is the exception**: when the row was due in the
    // head and ANY item of the turn is drawn, the row was re-keyed or taken,
    // and the place goes to the foot by the rules - waiting would only keep
    // the reader at the wrong row for the whole budget.
    const handle = list;
    const at = turn === undefined ? -1 : rowOfKey(rows, turn.key, place.anchor.key);
    const head = turn === undefined ? -1 : firstRowOf(rows, turn.key);
    const turnDrawn =
      turn !== undefined && viewport.querySelector(`[data-t="${CSS.escape(turn.key)}"]`) !== null;
    const waiting = at >= 0 && (at !== head || !turnDrawn);
    if (handle !== null && waiting && Date.now() - restoreStarted < RESTORE_MS) {
      // A remount swaps the handle, and the new one never received the move
      // the old one was given: the index alone cannot tell that apart.
      if (at !== restoreAsked || handle !== restoreList) {
        restoreAsked = at;
        restoreList = handle;
        handle.scrollToIndex(at, { align: 'start' });
      }
      restoreFrame = requestAnimationFrame(placeRestored);
      return;
    }
    restoreTries += 1;
    restoreFrame = restoreTries < RESTORE_TRIES ? requestAnimationFrame(placeRestored) : null;
    if (restoreFrame === null) giveUpRestore();
  }

  /**
   * Give up a restore that cannot land: the reader goes to the foot, following.
   *
   * `keepPlace` keeps the stored place above the row for a later visit;
   * `exhausted` marks it given up so a later entry does not reopen the walk.
   */
  function giveUpRestore(keepPlace = false, exhausted = false): void {
    restoring = null;
    restoreTries = 0;
    restoreStarted = 0;
    restoreCursor = null;
    clearRestoreWake();
    restoreAsked = null;
    restoreList = null;
    anchor = null;
    placeKept = keepPlace;
    if (keepPlace) {
      if (exhausted) places.markGivenUp(seat);
    } else {
      rememberPlace();
    }
    footHeld = true;
    working?.following(true);
    land();
  }

  // A restore still waiting must not land on a column that is going.
  $effect(() => () => {
    if (restoreFrame !== null) cancelAnimationFrame(restoreFrame);
    restoreFrame = null;
    clearRestoreWake();
    if (captureFrame !== null) cancelAnimationFrame(captureFrame);
    captureFrame = null;
  });

  /**
   * The seat the column last showed, so a real switch can hand the one it
   * left back.
   *
   * **Not read from the effect's cleanup**: cleanup runs before the next run
   * and cannot see whether the seat changed, while a re-run for the same seat
   * (the page handing props over again) is not a leave - leaving there would
   * answer with a refresh the handover never asked for.
   */
  let shownFor: string | null = null;
  $effect(() => {
    const which = seat;
    const previous = shownFor;
    shownFor = which;
    if (previous !== null && previous !== which) {
      untrack(() => conversations().live.get(previous))?.chat.leaving();
    }
  });

  /**
   * **A column that leaves the route is a seat nobody is drawing.** The
   * `shownFor` effect above tells the seat a SWITCH left; unmounting the
   * session page is a leave too, and without this the last-shown seat's
   * conversation stayed `shown` while the reader was on the Home or Board
   * page, keeping the gates that stop a hidden seat asking for pages open.
   */
  $effect(() => () => {
    const last = untrack(() => shownFor);
    if (last === null) return;
    untrack(() => conversations().live.get(last))?.chat.leaving();
  });

  /**
   * **The seat's terminal drawing (#2374).** The effect runs after the
   * update that first puts this seat's answer on screen, which is what the
   * switch's own timing is measured to - the mark is written where the
   * drawing landed, not where the click happened. Declared after the seat
   * effect above, so a switch has put the new seat's conversation in `held`
   * before this reads it: a mark written off the seat that is going would
   * time the wrong open.
   *
   * **Every terminal state draws a mark, and the mark says which one.** The
   * chain below mirrors the column's own state chain: the waking state (a
   * seat the roster does not name, or a spawn in flight - the composer's band
   * now draws its line, and the not-running line is the same state and shares
   * the word), then the refusal, then the read wait (the band's too), then the
   * empty state, then the rows. A waking or refused line is NOT the seat's content: the probe
   * records it as a placeholder and keeps the open armed, so the content's
   * later drawing is the one that measures click-to-first-row, and only it
   * lets a quiet follow.
   */
  function terminalState(): Parameters<typeof noteDrawn>[0] | null {
    if (held.turns.length === 0 && (waking || spawning)) return 'waking';
    if (held.refused !== null && rows.length === 0) return 'refused';
    if (!held.loaded) return null;
    // **A zero-turn window above a floor is still a read wait**: its history
    // is below the floor and the below-floor read has not landed yet.
    if (floorWaiting(held)) return null;
    if (rows.length > 0) return 'conversation';
    // **No item is only the settled empty state once nothing is owed.** While
    // an older page can still land, or a running turn's report is held in the
    // pin, the open stays unmarked so the rows that follow draw the
    // conversation mark and its painted mark rather than closing at the hold
    // line.
    if (
      pinned !== null ||
      outstanding > 0 ||
      working?.readOwed() === true ||
      (held.cursor !== null && held.cursor !== held.askedFor)
    ) {
      return null;
    }
    return 'empty';
  }

  /**
   * What the column measured where the drawn mark is written.
   *
   * **A drawn mark is a state, not a pixel**: this reads `held`, so a frame
   * where the record holds rows and the column drew none scores as drawn. The
   * geometry is what tells the two apart - a black column is one whose model
   * holds turns and whose viewport has no row with a box, or whose pin refused
   * itself on an undrawn newest row. Written once per open, never per frame.
   *
   * **`rows` counts the list's items**, which is one per turn except where a
   * turn was taken apart for height: the mark says the column drew something,
   * and the item count is the honest size of what it drew. A conversation
   * whose turns all fold to zero rows marks as `empty` above once its fill
   * has settled (or `refused` while a refusal stands), so a `conversation`
   * mark with `rows: 0` over a viewport is the black-column fault.
   */
  function drawnGeometry(): DrawnGeometry {
    // **No list is a reading, not an absence.** A conversation mark with no
    // geometry at all cannot be told from one whose measure was skipped, and
    // `rows: 0` says the column drew no list to measure.
    if (viewport === null) {
      return {
        scroll_top: 0,
        scroll_height: 0,
        client_height: 0,
        rows: 0,
        rows_visible: 0,
        pin_refused: false,
      };
    }
    const rows = viewport.querySelectorAll('[data-t]');
    let visible = 0;
    for (const row of rows) {
      if (row instanceof HTMLElement && row.offsetHeight > 0) visible += 1;
    }
    return {
      scroll_top: viewport.scrollTop,
      scroll_height: viewport.scrollHeight,
      client_height: viewport.clientHeight,
      rows: rows.length,
      rows_visible: visible,
      pin_refused: undrawnOverhang() > 0,
    };
  }

  $effect(() => {
    const state = terminalState();
    // **Only the rows' mark has a list to measure.** A waking or refused line
    // draws no list, and the empty state draws no turns. The measure is handed
    // over as a thunk: this effect runs on every update the column holds, and
    // the probe writes the mark once per open.
    if (state !== null) {
      noteDrawn(state, state === 'conversation' ? drawnGeometry : undefined);
    }
  });

  /**
   * Force the measure when a list mounted over turns drew no rows (#2830),
   * with room to draw them. One mount per open, so a list still empty after it
   * is not re-mounted on a loop. A column with no item to draw at all - every
   * held turn a zero-row one - is not that case: there is no row a remount
   * could produce.
   *
   * **A drawn row is the only healthy answer, not a reported viewport.**
   * `virtua` answers its last range while a scroll correction is parked, and a
   * correction the list cannot scroll to - the content already fits, or the
   * offset is clamped at an end - is never cleared. The range then stays the
   * pre-measure `[0, -1]` for the life of the mount while the viewport reads
   * healthy: on the 2026-11-04 open the record says 0 rows over a 1002px pane
   * (652.25 in the repro), and nothing drew until a seat switch remounted it.
   */
  function checkMeasured(): void {
    checkFrame = null;
    if (remeasured || held.turns.length === 0 || viewport === null) return;
    // **No room is no answer.** A hidden or collapsed pane has nothing to draw
    // yet, and the size that gives it room re-arms this check through the
    // watcher below.
    if (viewport.clientHeight <= 0) return;
    // **No item is not an unmeasured list.** A conversation whose turns all
    // fold to zero rows draws no `[data-t]` by design, and remounting the
    // list cannot make one.
    if (rows.length === 0) return;
    if (viewport.querySelectorAll('[data-t]').length > 0) return;
    remeasured = true;
    listEpoch += 1;
  }

  /**
   * Check two frames out: ResizeObserver notifications are delivered after a
   * frame's rAF callbacks, so the first frame would read a healthy list as
   * unmeasured in the same update that measures it.
   */
  function scheduleMeasureCheck(): void {
    if (remeasured || checkFrame !== null) return;
    checkFrame = requestAnimationFrame(() => {
      checkFrame = requestAnimationFrame(checkMeasured);
    });
  }

  /**
   * **Every list mount is checked for its own measure** (#2825): the effect is
   * keyed on the viewport the list binds, which changes exactly when a mount
   * does - not on the conversation, which a live seat replaces every frame.
   */
  $effect(() => {
    if (viewport === null) return;
    if (untrack(() => !held.loaded || held.turns.length === 0)) return;
    scheduleMeasureCheck();
  });

  /**
   * **An open that empties re-arms the one forced mount** (#2825) - an
   * occupant swap, a refusal, the seat going - so the next conversation this
   * column draws gets its own if the gate closes on it.
   */
  $effect(() => {
    if (!held.loaded || held.turns.length === 0) remeasured = false;
  });

  // A check still waiting must not land on a column that is going.
  $effect(() => () => {
    if (checkFrame !== null) cancelAnimationFrame(checkFrame);
    checkFrame = null;
  });

  // The first page is drawn at the end rather than the start, and that is not
  // a special case: the column OPENS following, so the first page is pinned by
  // the follow below like any other. A reader who scrolls away from the end
  // turns the follow off and the column stays where they left it.

  // A page landing moves the list head, and the last one leaves the
  // compensation on for one more tick: the landing's own layout pass is the
  // one the column's restore must stand out of the way of.
  $effect(() => {
    const now = held.prepends;
    if (now === accounted) return;
    accounted = now;
    settling = true;

    // Held in a variable rather than returned as this effect's cleanup: the
    // effect re-runs on EVERY update - `held` is a store read, so each one
    // hands over a new object - and a returned cleanup is run before each
    // re-run, which would cancel this timer on the next frame that arrived.
    if (timer !== null) clearTimeout(timer);
    timer = setTimeout(() => {
      settling = false;
      timer = null;
    }, 0);
  });

  // **A settled column ask drains one from the column's count**, whatever the
  // landing did to the list head: a crossing landing folds into position and
  // leaves `prepends` where it was, and still settles the ask it answers. The
  // conversation counts only column-issued asks, so an internal ask settling
  // beside the column's cannot drain this count early.
  $effect(() => {
    const now = held.settledAsks;
    if (now === settledCount) return;
    const delta = now - settledCount;
    settledCount = now;
    if (delta > 0) outstanding = Math.max(0, outstanding - delta);
  });

  // **A forgotten ask drains the rest**, and no page is coming for it: a
  // dropped socket takes the page in flight with it, a refusal answers with
  // none, and a swap settles the debt whole. Without this the count outlives
  // the ask it was armed for.
  $effect(() => {
    const now = held.dropped;
    if (now === drained) return;
    drained = now;
    outstanding = 0;
    accounted = held.prepends;
    settledCount = held.settledAsks;
    settling = false;
    if (timer !== null) {
      clearTimeout(timer);
      timer = null;
    }
  });

  // The timer goes with the column, which is the one thing the effect above
  // cannot do for itself.
  $effect(() => () => {
    if (timer !== null) clearTimeout(timer);
  });

  /**
   * The newest turn's own report row - the unit, and the figures in it -
   * folded the way the turn folds itself.
   *
   * **One fold and one pick, because the row has two readers**: the pin draws
   * it, and the turn's own copy of it stands aside. Which row that is is
   * answered here rather than worked out again at each of them - and the fold
   * itself is shared with the turn's own, so one arriving frame is folded
   * once rather than once per reader.
   */
  const newestRow = $derived.by((): { key: string; info: TurnInfo } | null => {
    const turn = newestTurn;
    if (turn === null) return null;
    const units = turnFold(turn, slot, inFlight(turn), !inFlight(turn), facts);
    for (let at = units.length - 1; at >= 0; at -= 1) {
      const unit = units[at];
      if (unit !== undefined && unit.kind === 'report') return { key: unit.key, info: unit.info };
    }
    return null;
  });

  /**
   * How long the finished row holds before it detaches into the turn.
   *
   * **A twin of the composer's beat rather than one shared value**: that one
   * holds a landed take's border green (`Composer.svelte`), this one holds a
   * finished turn's row, and the two are the same idiom at the same length.
   */
  const BEAT_MS = 450;

  /** The turn whose row the pin is holding, which is what the beat is about. */
  let carried: string | null = $state(null);
  /** The report unit the pin holds, so its detach into the turn is known. */
  let carriedRow: string | null = null;
  /** Whether the row being held is the finished one, on its beat before it detaches. */
  let beating = $state(false);
  /** The beat's own timer, held rather than returned as a cleanup: a frame arriving mid-beat re-runs this effect. */
  let beatTimer: ReturnType<typeof setTimeout> | null = null;

  function stopBeat(): void {
    if (beatTimer !== null) {
      clearTimeout(beatTimer);
      beatTimer = null;
    }
  }

  /**
   * Let the pin's row go, recording it as arrived.
   *
   * **The pin draws outside the conversation**, so the row it has been holding
   * was never observed; when it detaches into the turn the reader sees it
   * there for the first time, and that is a move rather than an arrival.
   */
  function releasePin(): void {
    // Read untracked: this runs from the pin's own effect, and a tracked read
    // of `carried` would make the effect's own write a reason to run again.
    const turn = untrack(() => carried);
    if (turn === null) return;
    // **The row the pin holds NOW, which a second result inside the beat can
    // have changed**, and the one it held when the beat began: both draw in
    // the turn when the pin lets go.
    const holding = untrack(() => (carried === newest && pinned !== null ? pinned.key : null));
    for (const row of new Set([carriedRow, holding])) {
      if (row !== null) recordArrival(turn, `${turn}:${row}`);
    }
    carriedRow = null;
  }

  // The pin follows the newest turn: a turn being written takes the row, and a
  // turn that finished under the pin keeps it for one beat before it detaches
  // into the turn.
  //
  // **The effect re-runs on every frame**, so what it reads of its own state it
  // reads untracked - a tracked read of `carried` would make its own write a
  // reason to run again, and the beat a reason to re-arm itself forever.
  $effect(() => {
    const which = newest;
    const holding = newestRow !== null && newestRow.info.running;
    if (which === null || newestRow === null) return;
    if (holding) {
      // A turn being written takes the row back, whichever turn was beating
      // under it - the next turn can start inside the last one's beat.
      if (untrack(() => carried) !== which || untrack(() => beating)) {
        releasePin();
        carried = which;
        beating = false;
        stopBeat();
      }
      carriedRow = newestRow.key;
      return;
    }
    // A row that arrived finished is the turn's own, not the pin's: only the
    // turn this column watched run is carried over, and only once.
    if (untrack(() => carried) !== which || untrack(() => beating)) return;
    carried = which;
    carriedRow = newestRow.key;
    beating = true;
    stopBeat();
    beatTimer = setTimeout(() => {
      releasePin();
      beating = false;
      carried = null;
      beatTimer = null;
    }, BEAT_MS);
  });

  // The timer goes with the column, which is the one thing the effect above
  // cannot do for itself.
  $effect(() => () => stopBeat());

  /**
   * The row the pin is holding right now, if any: the whole of the turn being
   * written, and the beat after it ends.
   *
   * **One fact with two readers**, and it is the ROW rather than a yes: the
   * pin draws it, and the turn's own copy of that same row stands aside. The
   * key is checked rather than trusted, so a beat that outlived its turn - an
   * occupant swapped under the page - holds nothing.
   */
  const pinned = $derived(
    newestRow !== null && (newestRow.info.running || (beating && carried === newest))
      ? newestRow
      : null,
  );

  /**
   * The key of the row the pin is drawing, or `null` when it holds none.
   *
   * **One expression with two readers**: the list stands the row aside before
   * it slices a tall turn, and the turn's own copy stands aside behind the
   * same key. Two copies of this expression drifting apart would draw the row
   * twice or lose it.
   */
  const carriedKey = $derived(pinned?.key ?? null);

  /**
   * What the follow pass runs on: the seat, the turn count, and every HEIGHT
   * the end of the conversation moves with.
   *
   * **The seat travels in the key as consistency, not as the mechanism**:
   * what re-runs the pass on a switch is the arriving conversation's own
   * record being published to the column, which the effect watches (measured:
   * six constructions tried, none where the key decides) - so the seat is in
   * the key so two seats with the same number of turns cannot collide, belt
   * and braces beside the publish that does the work (#1673).
   *
   * **The height term is #1759's other half.** A row measures after the frame
   * that grew it has published, and the beat's hand-over moves the newest row
   * with no publish at all - so the pass runs on the newest row's own measured
   * height, which is an observer of a different node from the column's content
   * and survives the notification a browser drops under load.
   */
  const follows = $derived(
    held.turns.length === 0
      ? null
      : `${seat}:${held.turns.length}:${rowSizes.sizeOf(newest) ?? ''}`,
  );

  /**
   * The beat's hand-over is a height no frame carries: effects run after the
   * DOM update, so this lands on the layout the moved row made.
   */
  let wasBeating = false;
  $effect(() => {
    const now = beating;
    if (wasBeating && !now && held.following) land();
    wasBeating = now;
  });

  // The composer's surface draws this row now, so the column publishes it: the
  // strip lane lives in the foot, and the fold that mints the row lives here.
  // Two effects because the cleanup must fire on a seat CHANGE and on unmount,
  // not on every frame that republishes the row.
  $effect(() => {
    const key = seat;
    return () => pinnedRow.set(key, null);
  });
  $effect(() => {
    pinnedRow.set(seat, pinned?.info ?? null);
  });

  /**
   * The dispatches the loaded conversation can reach, published for the
   * agents list.
   *
   * **A list entry that cannot lead to its row must not be shown.** The
   * record's list is the session's whole history while these turns are a
   * window of it, so an instance whose dispatch is not in a loaded turn -
   * and whose turn the transport can no longer page back to - would give a
   * click that goes nowhere.
   */
  $effect(() => {
    subagents.syncReachable(reachableIds(held.turns));
  });

  /**
   * How much of the foot is a slot the list has reserved for the newest turn
   * and not drawn yet.
   *
   * **Both sides in the list's own coordinates**, so the scroll element's own
   * padding stays out of it: the container's committed height minus the
   * item's own box, read live. Zero where nothing can be read - the newest
   * turn outside the drawn window, a DOM with no layout - which is the honest
   * answer where a reservation and a drawn row cannot be told apart.
   */
  function undrawnOverhang(): number {
    if (viewport === null || newest === null) return 0;
    // The item that ENDS the turn: a turn taken apart is several items, and
    // the foot is the last of them (`data-tend`), not the first.
    const wrapper = viewport.querySelector(`[data-t="${CSS.escape(newest)}"][data-tend]`);
    const item = wrapper?.parentElement;
    const container = item?.parentElement;
    if (!(item instanceof HTMLElement) || !(container instanceof HTMLElement)) return 0;
    const drawn = item.offsetHeight;
    const reserved = container.offsetHeight - item.offsetTop;
    return drawn < reserved - 1 ? reserved - drawn : 0;
  }

  /**
   * Pin the foot: the scroll's own maximum, which is where the browser clamps.
   *
   * **Through the element rather than through the list's handle, and that is
   * what makes it land.** `scrollToIndex` computes its target from the row
   * sizes the list has already measured, and a row that grew in this very
   * update is measured a moment LATER - so a scroll computed that way lands at
   * the end of the previous total and leaves the newest content below the fold
   * until the next frame happens to arrive, which on a turn that has just
   * settled is never. Asking the element for `scrollHeight` cannot be early or
   * late for a row the list has DRAWN: the browser clamps it to that row's own
   * foot - and where the number counts a row not drawn yet, the reservation
   * check below holds the pass back rather than land on it.
   *
   * The view this client replaced pinned the same way: while `auto_scroll`
   * was on, every render set its scroll target to its own max.
   */
  function land(force = false): number {
    if (viewport === null) return 0;
    // **Never pin the element a keyed list is replacing.** Svelte 5.58.1
    // defers a keyed block's DOM commit to the next batch in synchronous
    // mode, so a follow effect woken in the same flush can run while the
    // outgoing list's element is still attached. A pin there is a write
    // nobody sees; the new list's attachment sets `viewport` again and the
    // effect runs for it once.
    if (viewportKey !== untrack(() => listKey)) return 0;
    // **The pin may move the reader only where they stand at the foot, or
    // where their own send or answer armed the follow.** Every other arm of
    // the follow - a handoff's successor, a turn landing, a new row - is an
    // arrival, and an arrival holds the position the reader chose.
    // Read untracked: the pass runs from effects, and its own write to
    // `footHeld` must not make that effect a reason to run again - a second
    // pass would write the same offset and record a pin nobody asked for.
    if (!force && !untrack(() => pinning())) return 0;
    // **The reader's own ask is the arm, and it outlives a held-back pass.**
    // A forced pass can still be stopped below by a reserved row with nothing
    // written; the next pass is unforced, so unless the ask counts as standing
    // at the foot here, the click that hid its own control is never paid.
    if (force) footHeld = true;
    const foot = viewport.scrollHeight;
    // **Except where that number counts a row the list has not drawn yet.**
    // An appended turn is reserved a slot at the list's estimate and drawn a
    // frame later, so the foot runs past the content: pinning to it lands the
    // reader on empty space, and the clamp back - the row measures shorter
    // than the estimate - sweeps the window down and up again, dropping and
    // re-creating every row in the band. That is the blink on a send, where a
    // turn is appended while the reader is at the foot and the sweep crosses
    // the rows they are looking at. The pass waits for the draw instead; the
    // size change the measurement lands re-fires it.
    //
    // **Only an overhang counts, and only the newest turn's.** A foot SHORT
    // of the drawn rows is the model lagging a row that grew, where the pin
    // is what pulls the reader down after it; and a reader away from the foot
    // has the newest turn outside the window, where their pin is the jump
    // down to it and must go through.
    if (undrawnOverhang() > 0) return foot;
    // **Hold at the list's own bottom while the browser's runs ahead of it.**
    // A row that grew in this update is already in the browser's scrollHeight,
    // and the list measures it a callback later. A scroll written past the
    // measured content makes the list compute its window past its own end, so
    // it drops rows that are on screen and draws them again when the
    // measurement lands - the whole conversation flickering while a turn is
    // live. The pin stops at the model and lands again next frame, when the
    // growth is measured.
    const max = foot - viewport.clientHeight;
    const model = modelFoot();
    let target = foot;
    // **An open PLACES its reader; only a settled following column holds.**
    // The hold stops the pin at the end the list has measured, so a row that
    // grew in this update is not scrolled past before the measurement lands.
    // That is the right answer while a turn is live and the reader is
    // following it. It is the wrong answer on an open: a kept conversation's
    // rows are already in the element while the list measures them a pass
    // later, so the model's foot sits far ABOVE the element's - and holding
    // there lands the reader near the top of the conversation and then walks
    // them down as the measurement catches up. `openPlaced` is false until
    // the model reaches the element's own end, so it is the open placing its
    // reader: write the element's own foot and do not schedule the retries a
    // hold would.
    if (model !== null && max > model && placed !== null && openPlaced) {
      // **The pin never passes the end the list has measured.** It holds
      // there and comes back for the growth on a later frame; the two-frame
      // budget bounds only the deferred retries, never the hold, so a stream
      // that grows the row every frame still cannot write past the model.
      // **And it never drags the reader back to that end.** The hold is a
      // ceiling on a forward write; a reader already past the model's foot -
      // an entry that placed at the element's, with rows arriving below it -
      // would otherwise be pulled up to the model and glided back down as it
      // measured, which is the entry walk this column is meant to have lost.
      target = Math.max(model, viewport.scrollTop);
      if (repinTries < REPIN_TRIES) {
        repinTries += 1;
        repin();
      }
    } else {
      repinTries = 0;
    }
    // The furthest end this pin may reach, in the element's own offsets.
    const reachable = model !== null && max > model ? model : max;
    // **A following column glides to the foot; a jump is the reader's own.**
    // The button's press (`force`) and a reader who asked for less motion
    // take the same number in one write - both ARE the landing, and there is
    // nothing to watch move. **So does an open**: the first pin of an open,
    // a switch's or a return's, places the reader rather than following a
    // foot that moved, and `placed` is null until one has landed. Every later
    // pass travels there, so a streamed line and a row measuring taller read
    // as the column following rather than as the page snapping.
    // **A pass that has nowhere to travel takes the write below**, which is
    // one offset already at its end rather than 160ms of frames writing it.
    const want = Math.min(target, max);
    if (
      !force &&
      placed !== null &&
      openPlaced &&
      wantsMotion() &&
      Math.abs(want - viewport.scrollTop) > FOOT_QUANTUM
    ) {
      startGlide(want, reachable);
      return foot;
    }
    // **The write is unconditional, and the token comes from the read-back.**
    // `scrollTop` clamps to `scrollHeight - clientHeight`, so what the write
    // lands on is not what it asked for, and only the read-back knows whether
    // the offset moved - a write of the value the element already holds is
    // not a scroll and fires no event, so arming the token for it would leave
    // it armed with no echo coming, to be eaten by the next real event the
    // browser fires - a clamp the follow then misreads as the reader.
    const was = viewport.scrollTop;
    viewport.scrollTop = target;
    // **Where it landed, and whether that is the foot.** The hold branch
    // writes short of the maximum on purpose, so the record cannot assume a
    // pin lands at the foot; the read-back already says which it was.
    if (viewport.scrollTop !== was) {
      const room = viewport.clientHeight;
      pinEcho = {
        at: viewport.scrollTop,
        foot: viewport.scrollTop >= max,
        height: foot,
        room,
      };
      // The write leaves this layout behind, echo or not (see the glide's
      // landing).
      lastSeen = { content: foot, room };
    }
    // Where the column last left the reader, which is the foot the browser
    // clamped the pin to.
    placed = viewport.scrollTop;
    // **The mount has settled when the model reaches the element's own end.**
    // Until then every pass is the entry placing its reader - instantly - and
    // only the first growth after it is the column following.
    // **An empty column is not a settled one.** On the mount's first pass the
    // element and the list both read zero, and `max <= model` is trivially
    // true - so the first content frame took the follow glide and a
    // conversation opened for the first time travelled down from the top of
    // the column. Both sides have to have something to agree about.
    // A browser floors the element's numbers and the list reports a fraction,
    // so the two ends rarely agree exactly; the file's own foot comparisons
    // carry the same quantum.
    if (!openPlaced && model !== null && max > 0 && max - FOOT_QUANTUM <= model) {
      openPlaced = true;
    }
    // **The pin leaves the reader at the end it could reach**: the browser's,
    // or the list's own while the browser counts a row it has not drawn. Both
    // are the foot for the next arrival's decision - give or take the fraction
    // the browser rounds the offset to.
    // **The value is read here rather than back out of `footHeld`**: `land()`
    // runs from the follow's own effect, and a read of that state would make
    // the write below a dependency - the effect re-runs and pins twice for one
    // landing.
    const landedAtFoot = viewport.scrollTop >= reachable - FOOT_QUANTUM;
    footHeld = landedAtFoot;
    // **A pin that lands at the foot is the reader leaving their place.** The
    // pin's own echo returns to the scrolled handler before the foot branch
    // there, so the record has to be cleared here - a place left standing is a
    // row a later document return restores for a reader who moved on.
    if (landedAtFoot) {
      // **A send or an answer is the reader asking for the latest**, so it gives
      // up a place a restore gave up on and kept. A landing nobody asked for -
      // the give-up's own pin, an append's - leaves it for the next return.
      if (held.send_armed) placeKept = false;
      anchor = null;
      rememberPlace();
    }
    return foot;
  }

  /** How many deferred retries one hold at the list's model schedules. */
  const REPIN_TRIES = 2;
  /** How many of those frames the current hold has already spent. */
  let repinTries = 0;
  /** A pin deferred to the next frame, while the list measures the row that grew. */
  let repinFrame: number | null = null;

  /**
   * Land again once the list has measured what the browser already counted.
   *
   * **A frame, not a tick**: the list's measurement is a ResizeObserver
   * callback, delivered before the next frame's callbacks - so the next
   * animation frame is the first moment the pin can be written against it.
   * One frame is held at a time, and a reader who has left the foot by then
   * is left where they are.
   */
  function repin(): void {
    if (repinFrame !== null) return;
    repinFrame = requestAnimationFrame(() => {
      repinFrame = null;
      if (held.following) land();
    });
  }

  /**
   * The bottom the list itself has measured, as a scroll offset; `null`
   * before the list has a handle to ask.
   *
   * **The element's own room, not the list's report of it.** What can lag
   * behind the browser is the content the list has measured, and a column
   * whose room changed must pin on that change at once rather than wait for a
   * measurement nothing moved.
   *
   * `padTop` is the pane's top padding, which the browser's scrollable end
   * counts and the list's measured content does not.
   */
  function modelFoot(): number | null {
    if (list === null || viewport === null) return null;
    return Math.max(0, list.getScrollSize() - viewport.clientHeight) + padTop;
  }

  /** The ask already answered, so a repeat of the same token is not acted on twice. */
  let answeredAsk: number | null = null;
  /** An ask still being worked: its row is not loaded yet, and pages are being pulled. */
  let asking = false;

  /**
   * The header's ask: reveal the latest compaction.
   *
   * Through the list's handle rather than the element, because the row may
   * not be drawn - and the jump it performs lands past the notch, so the
   * follow turns off the way it does when anyone scrolls away from the foot.
   * Nothing else has to remember it.
   *
   * **The cut is often older than what is loaded**, so the ask walks the
   * history: each page that lands re-runs this effect, and it stops asking
   * when the history runs out rather than retrying forever.
   */
  $effect(() => {
    const ask = $scrollAsk;
    if (ask !== null && ask.token !== answeredAsk) {
      answeredAsk = ask.token;
      asking = true;
    }
    if (!asking || !held.loaded) return;
    // A dispatch's row may sit in a turn the virtualised list has not drawn:
    // scroll to its turn first, then chase the row, which mounts a frame
    // after the scroll that asked for it.
    if (ask?.what === 'dispatch' && ask.call !== undefined) {
      const wanted = ask.call;
      const at = turnOfDispatch(held.turns, wanted);
      const turn = at === null ? undefined : held.turns[at];
      if (turn !== undefined) {
        asking = false;
        // The item that draws the dispatch's own call row: a taken-apart turn
        // may hold it far below its first item, and landing on the turn's head
        // would leave the reveal chasing a row the window never reaches. The
        // call is matched by its tool_use id, not by a name spelled from it:
        // the fold's own naming carries the occurrence, and a spelled name
        // would silently stop matching it.
        const item = rowOfCall(rows, turn.key, wanted);
        if (item >= 0) list?.scrollToIndex(item, { align: 'start' });
        // The row mounts with the turn, and a tall turn takes real time to
        // draw: the chase runs on a wall-clock budget rather than frames, so
        // a slow mount is not mistaken for a dispatch that is not there.
        const until = Date.now() + 2500;
        // A revealed row does not stay where it was put: the turn it lives in
        // has just mounted with estimated heights and corrects itself as it
        // measures, and the row's own open grows it. Both move the row AFTER
        // the reveal's scroll - the reproduced "first click random, second
        // click right". Re-place it, without re-opening or re-flashing, until
        // it holds still.
        //
        // RECORDED ACCEPTANCE, not a pinned test: this loop and the anchor
        // re-capture ride real layout - the virtualiser measuring, the row
        // growing on open - and jsdom performs no layout, so the suite cannot
        // distinguish it from a no-op. The class it leaves open is the
        // landing's exactness under post-mount movement; the acceptance is
        // the maintainer clicking a cold row on the live page (it did, and the fix is
        // what they signed off), and the reintroduction would read exactly as
        // "first click random, second click right" did. The unit-level half
        // IS pinned: reveal's instant, nearest argument in subagents.test.
        const settle = () => {
          if (viewport === null) return;
          const row = callRow(wanted, viewport);
          if (row === null) return;
          const box = row.getBoundingClientRect();
          const seen = viewport.getBoundingClientRect();
          // Only when the settle moved the row clean out of view: a small
          // drift is left alone, because re-centring it here is the second
          // step the reveal just stopped taking.
          if (box.bottom < seen.top || box.top > seen.bottom) {
            row.scrollIntoView({ behavior: 'auto', block: 'nearest' });
            if (captureAnchor()) owed = null;
          }
        };
        const chase = () => {
          // The reveal scrolled: re-capture the anchor HERE, so the column's
          // own restorer (which runs on the layout mutations the reveal's
          // open causes) holds this new place rather than pulling the reader
          // back to the row they left.
          if (reveal(wanted)) {
            if (captureAnchor()) owed = null;
            // The first pass waits a beat for the mount's own measurements to
            // land; the rest catch whatever settled behind them.
            const settleUntil = Date.now() + 1000;
            const hold = () => {
              settle();
              if (Date.now() < settleUntil) later(hold, 120);
            };
            later(hold, 400);
            return;
          }
          if (Date.now() < until) later(chase, 60);
        };
        later(chase, 0);
      } else if (held.cursor === null) {
        // The real top: the dispatch is not in this conversation at all.
        asking = false;
      } else {
        // Keep asking while pages land: `older()` answers false for a fetch
        // already in flight as well as for the top, and treating that as the
        // top is what made an older dispatch's click do nothing at all. The
        // empty-page beat is a third false - a chase that stops on it stands
        // the click down until the beat passes, rather than spinning.
        loadOlder(MORE_TURNS);
      }
      return;
    }
    const at = latestCompaction(held.turns);
    const cut = at === null ? undefined : held.turns[at];
    if (cut !== undefined) {
      asking = false;
      // A compaction boundary sits where the conversation was cut, so the cut
      // is a row of the turn the search names; the turn's first item is the
      // nearest item to it, and the reader's own walk to the row follows.
      const item = firstRowOf(rows, cut.key);
      if (item >= 0) list?.scrollToIndex(item, { align: 'start' });
      return;
    }
    if (!loadOlder(MORE_TURNS)) asking = false;
  });

  /**
   * The reveal chase's timers, kept so the column can clear them.
   *
   * **A chase otherwise outlives the column it was started on**: it runs on a
   * wall-clock budget of seconds, and an unmount mid-chase leaves it firing
   * into a document that may be gone - the jsdom suite caught exactly that as
   * an unhandled timeout from a page teardown. Every step is registered here
   * and cleared with the column.
   */
  const chaseTimers: ReturnType<typeof setTimeout>[] = [];
  function later(step: () => void, ms: number): void {
    const id = setTimeout(() => {
      const at = chaseTimers.indexOf(id);
      if (at >= 0) chaseTimers.splice(at, 1);
      step();
    }, ms);
    chaseTimers.push(id);
  }
  $effect(() => () => {
    for (const id of chaseTimers) clearTimeout(id);
    chaseTimers.length = 0;
  });

  // A reader at the end FOLLOWS the newest turn: that is what the end of a
  // conversation means, and a page that grew without the view moving would
  // lose the very thing it was opened on. A reader anywhere else is left
  // exactly where they are - the state is the reader's own, and the two
  // transitions that set it are the two below.
  $effect(() => {
    // **A restore in flight owns the placement.** A return re-arms the hold
    // while `restoring` still names the row to place; a follow pass there
    // lands the short element's foot, writes the offset with no anchor and
    // deletes the place the reader left. The restore's own frame places them.
    if (restoring !== null || follows === null || !held.loaded || !held.following) return;
    land();
    // A landing while the reader is at the latest can take the held set over
    // the window, and this is the place that knows what is on screen: the
    // window settles here rather than in the conversation, which cannot see
    // whether the column fits.
    settleWindow();
  });

  /**
   * The turn keys the list draws, as one Set per `rows` array.
   *
   * **Keyed on the array, not rebuilt per reader.** `rows` is a fresh array on
   * every publish, and the fit fill asks whether a turn has an item - one walk
   * per `rows` identity rather than one per call and per measuring row.
   */
  const listedOf = new WeakMap<readonly ChatRow<HeldTurn>[], ReadonlySet<string>>();
  function listedTurns(rows: readonly ChatRow<HeldTurn>[]): ReadonlySet<string> {
    const known = listedOf.get(rows);
    if (known !== undefined) return known;
    const built = new Set<string>(rows.map((row) => row.turn.key));
    listedOf.set(rows, built);
    return built;
  }

  /**
   * The badge's last count, keyed on what can move it.
   *
   * **A live turn growing its frames does not change the count**: the turn
   * list's length and last key, the rows' length and the parked-after turn
   * stay as they were, so a counter storm re-uses the last answer instead of
   * rebuilding the newer-turn list per frame.
   */
  let badgeSeen: {
    turns: number;
    last: string | null;
    rows: number;
    from: string | null;
    value: number;
  } | null = null;

  /**
   * The badge: every turn appended since the reader parked, capped at nine.
   *
   * The mark is the turn the reader parked after, taken on the first parked
   * run. A reader who returns to the foot is following again, so the mark
   * goes and the next park starts from the turn that is newest then.
   */
  $effect(() => {
    const turns = held.turns;
    if (!parked) {
      badgeFrom = null;
      badge = 0;
      badgeSeen = null;
      return;
    }
    if (badgeFrom === null) {
      badgeFrom = turns[turns.length - 1]?.key ?? null;
      badge = 0;
      badgeSeen = null;
      return;
    }
    const at = turns.findIndex((turn) => turn.key === badgeFrom);
    if (at < 0) {
      // The turn the reader parked after is no longer held, so the stretch
      // they missed cannot be counted from it; the next park starts fresh.
      // **A seat switch re-arms by resetting the marker**, so this branch is
      // only a marker the record itself lost (a merge or a compaction) - and
      // that one restarts the count rather than guessing at it.
      badgeFrom = null;
      badge = 0;
      badgeSeen = null;
      return;
    }
    const last = turns[turns.length - 1]?.key ?? null;
    if (
      badgeSeen !== null &&
      badgeSeen.turns === turns.length &&
      badgeSeen.last === last &&
      badgeSeen.rows === rows.length &&
      badgeSeen.from === badgeFrom
    ) {
      badge = badgeSeen.value;
      return;
    }
    if (at >= turns.length - 1) {
      badge = 0;
      badgeSeen = { turns: turns.length, last, rows: rows.length, from: badgeFrom, value: 0 };
      return;
    }
    // **Only a turn the list draws is announced.** A zero-row turn appended
    // while the reader is parked draws no item, so counting it would promise
    // a new turn the press to the foot cannot show. The newer turns are few
    // (usually the live one), so walk the drawn rows from the foot while
    // their turn is one of them:
    const newer = turns.slice(at + 1).map((turn) => turn.key);
    let unseen = 0;
    let previous: string | null = null;
    for (let index = rows.length - 1; index >= 0; index -= 1) {
      const key = rows[index]?.turn.key ?? null;
      if (key === null || key === previous) continue;
      previous = key;
      if (!newer.includes(key)) break;
      unseen += 1;
      if (unseen >= 9) break;
    }
    badge = unseen;
    badgeSeen = { turns: turns.length, last, rows: rows.length, from: badgeFrom, value: unseen };
  });

  /**
   * **A conversation that does not fill the column has no top to scroll to.**
   * The reach ask rides a scroll event, and a column whose whole held window
   * fits its room never fires one - so a seat that opens on a page with
   * history above it could not page back at all until a turn grew enough to
   * overflow (#2139). The fitting state is its own trigger: while everything
   * held fits the room and the walk has somewhere to go, ask for the page
   * above; every landing publishes the record, so the check runs again and
   * the fill continues until the column overflows or the history ends.
   *
   * **Nothing is read before there is a layout to read**: an unmeasured list
   * reports no height, which reads as fitting, and a fill asked on that would
   * take a page it does not need.
   */
  function fillFittingRoom(): void {
    // **A seat being entered pays no page fetch** (`entering`): the fit is
    // read again once the entry's own draw has painted.
    if (entering) return;
    // **A refused conversation is recovered by the reader's retry control when
    // it draws no rows (zero turns, or held turns folding to no rows), their
    // next pull, or a reopen**, which re-asks the refused read: the floor
    // cursor for a zero-turn window above a floor or an adopted-floor walk
    // still owed, the refused older cursor when the refused read was older,
    // and the newest page otherwise when nothing is in flight. A refusal
    // publishes; without this the fill re-asks on every refusal at the frame
    // cadence (#2411).
    if (!held.loaded || held.refused !== null) return;
    // A page that repeats the cursor it was asked with is the walk's own
    // stop; the fill stops on it too. **The mark is the conversation's**,
    // cleared where its ask bookkeeping is cleared - so a refusal, a dropped
    // socket and a swap all free the fill, and an empty page leaves the
    // beat's own timer pacing the same cursor's retry.
    if (held.cursor !== null && held.cursor === held.askedFor) return;
    // **No item to draw is a column that fits.** There is no row to measure
    // and no scroll to reach the top with; while a cursor names history above
    // (a newest page holding only zero-row turns), ask for it directly rather
    // than stranding the column on its hold line.
    if (rows.length === 0) {
      fillOlder(pageTurns());
      return;
    }
    if (viewport === null || viewport.scrollHeight === 0) return;
    // Above the loop, so an overflowing column pays one read, not one per
    // turn before it learns there is nothing to fill.
    if (!holdsEverything()) return;
    // **Every held turn that draws an item has to have reported its height.**
    // A list still drawing its rows reads short, and one read short takes a
    // page it does not need; a window that fits is a window whose every row
    // was drawn, so the measured set is the honest test of "there is nothing
    // left to scroll". A held row draws nothing and reports nothing until its
    // drain, and a turn that folds to zero rows is no item at all - neither
    // ever measures, so both are skipped.
    const listed = listedTurns(rows);
    for (const turn of held.turns) {
      if (turn.held === true) continue;
      if (!listed.has(turn.key)) continue;
      if (rowSizes.sizeOf(turn.key) === undefined) return;
    }
    fillOlder(pageTurns());
  }

  /**
   * The events the fill runs on: every landing and a refusal.
   * **Not every published frame**: a seat emits on every frame it folds, and
   * the fill has nothing to say about most of them.
   *
   * **The landing half is a COUNT, not the cursor.** A reconnect's newest page
   * can answer with the very cursor and turns the record already held, so a
   * key built from those fields woke for neither the drop nor the page that
   * made the history answerable again - the mark's fourth missed edge, as a
   * trigger (#2411). `pages` moves on every landing.
   *
   * **Neither the cursor nor the seat belongs here.** A return to a kept
   * conversation asks its newest page on the way in (`showing`), so the
   * column is never handed a conversation to draw with no landing behind it;
   * a seat swapped for a fresh one arrives as the empty edge.
   */
  const fills = $derived(held.loaded ? `${held.pages}:${held.refused ?? ''}` : '');

  /**
   * The frame-deferred check, run on the edges above.
   *
   * **The read waits a frame**, because the sizes right after a landing are
   * the layout BEFORE the rows it added are measured: a column that is about
   * to overflow reads as fitting there. The size observer below catches the
   * other half - the layout settling - so a check that waits here and finds
   * nothing still gets one when the rows report.
   *
   * **An empty page's beat is waited out rather than refused.** Its ask is
   * held off until the stamped beat, and a quiet seat publishes nothing to
   * wake the fill, so the fill schedules the retry itself (#2411). No mark
   * crosses the wait: the landing cleared it, and `older`'s own beat gate is
   * what holds the early checks back.
   */
  $effect(() => {
    const edge = fills;
    const element = viewport;
    // **A column with no item has no list element to wait for**: a page whose
    // turns all fold to zero rows draws the hold line, and the fill reads the
    // fit from its own state (see fillFittingRoom).
    if (edge === '' || (element === null && rows.length > 0)) return;
    return untrack(() => {
      if (held.refused !== null) return;
      if (held.reaskAt !== null) {
        // **One millisecond late on purpose.** `takePage` stamps `emptyAt`
        // and `reaskAt` from separate clock reads, so a timer computed from
        // `reaskAt` can land a fraction before `older`'s own beat gate, be
        // refused, and leave a quiet fitting seat with nothing re-armed.
        const delay = Math.max(0, held.reaskAt - Date.now()) + 1;
        const timer = setTimeout(() => {
          // **A cut's failed re-fetch retries itself.** The fill refuses to
          // act on an overflowing column, and a cut leaves exactly that; the
          // cut's rows are owed regardless, and the beat just waited out is
          // the pacing.
          const chat = working;
          if (chat !== null && chat.retryCut()) {
            chat.markColumnAsk();
            outstanding += 1;
            return;
          }
          fillFittingRoom();
        }, delay);
        return () => clearTimeout(timer);
      }
      const frame = requestAnimationFrame(() => fillFittingRoom());
      return () => cancelAnimationFrame(frame);
    });
  });

  /**
   * The place a reader away from the foot is holding, put back whenever the
   * conversation changes around them.
   *
   * **The other half of the follow's pass.** That one pins the foot for a
   * reader who is at it; this one holds the row for a reader who is not.
   *
   * **Scheduled only when the rows above the anchor REORDERED** (#1734). A
   * size change under them is the observer's pass - it fires post-layout and
   * the `restored` counter below guards the overlap - and a frame that moved
   * nothing schedules nothing, where a pass per frame was the per-frame rAF
   * cost the issue measured. What is left is the move no observer event
   * reports: an equal-height reorder puts the anchor row somewhere else with
   * the sizes unchanged, and the signature of the keys above it is the data
   * that says so. (The follow's own second look is gone for the same reason:
   * at the foot an equal-height move changes nothing, and any size change is
   * the observer's.)
   *
   * **Skipped while the prepend compensation is on**: that path holds the
   * reader by the list's own compensation as older turns arrive above them,
   * and two hands on the scroll is one too many.
   */
  $effect(() => {
    const park = held;
    const moving = compensating;
    // **A return's own placer owns the scroll until its row is drawn.** The
    // pass runs again when the place is taken or dropped, so nothing is owed
    // for the frames it stands aside on.
    if (restoring !== null) return;
    // **A conversation that no longer holds the anchored row goes to the
    // latest** (the rule a compaction or a trim is written for). The pass
    // below would retry a lookup for a row nothing holds, and a parked reader
    // would sit on a place that no longer exists; the latest is the one place
    // that does. Not a clamp to whatever row is left - that is a place the
    // reader never chose. **Only over a conversation that has loaded**: a
    // replacement empties the record until its successor's page arrives, and
    // that transient is not rows gone - a re-spawn onto the same claude
    // session must keep the place it is about to draw again.
    const heldBy = anchor;
    if (
      park.loaded &&
      heldBy !== null &&
      !park.turns.some((turn) => turnHasRow(turn, heldBy.key))
    ) {
      // **A row the loaded conversation no longer holds goes to the latest.**
      // The trim and the compaction drop whole pages, and a place naming a
      // row nothing draws is a place the pass would retry forever. **A row a
      // window has merely not read yet is the restore's**: it owns the
      // placement while it pages toward the turn (`restoring`), so a parked
      // pass here is looking at a record that has already outlived the row.
      anchor = null;
      placeKept = false;
      rememberPlace();
      footHeld = true;
      working?.following(true);
      land();
      return;
    }
    // **A follow that cannot pin is a parked reader here too.** The gate can
    // refuse a follow that is on (the third state the way-back and the
    // observer's restore already serve), and skipping the pass on the flag
    // alone would leave that reader with neither the pin nor the anchor.
    if (anchor === null || (park.following && pinning()) || !park.loaded || moving) {
      // No anchor parked, nothing owed: the next parked run schedules against
      // a clean slate rather than against an order from before the episode.
      owed = null;
      owedUnplaced = false;
      return;
    }
    const above = keysAbove();
    // **A null signature is a pass too**, because the anchor row can be gone
    // rather than merely out of the drawn window: the fold can re-key a row in
    // place, and without a pass the lookup would miss for every landing after
    // it. The restore re-captures on the miss (#1834). **An unplaced pass
    // retries even at an unchanged signature**, or a stamp with nothing under
    // it would swallow every later publish.
    if (above === owed && !owedUnplaced) return;
    const want = above;
    const seen = restored;
    const settled = requestAnimationFrame(() => {
      // The debt is paid HERE, by the pass that runs - so a teardown's cancel
      // before the paint leaves it standing for the next run to re-arm.
      if (restored === seen) restoreAnchor();
      if (!owedUnplaced) owed = want;
    });
    return () => cancelAnimationFrame(settled);
  });

  /**
   * The ordered keys of the drawn rows above the anchor, as one signature -
   * or `null` when the anchor row is not drawn at all.
   *
   * Read off the document rather than the model because the fold decides the
   * order - the rows are what the reader sees move - and attribute reads
   * force no layout, unlike a box. **`null` rather than a slice running to
   * the window's end**: an anchor out of the drawn window has nothing for a
   * pass to restore, and the window's own churn (rows entering and leaving it
   * as the reader scrolls) is not a reorder.
   */
  function keysAbove(): string | null {
    if (viewport === null || anchor === null) return null;
    const keys: string[] = [];
    for (const row of viewport.querySelectorAll('[data-k]')) {
      const key = row.getAttribute('data-k') ?? '';
      if (key === anchor.key) return JSON.stringify(keys);
      keys.push(key);
    }
    return null;
  }

  /**
   * Where the previous scroll event left the reader, so an event's own
   * DIRECTION is readable - which is what tells the reader's return from a
   * clamp at the foot.
   */
  let movedFrom = 0;

  /** Where the reader is, and whether they have reached the top. */
  function scrolled(offset: number): void {
    // **A return's own placer owns the scroll until its row is drawn**, the
    // same reason the hold pass stands aside. The mount's own events are not
    // the reader's: a fresh list reports its start at zero, and a returning
    // one reports its pre-place position, which can read as the foot and
    // re-arm the follow over the place being restored. The tracker still
    // moves, so the reader's first gesture after the landing reads its own
    // direction.
    if (restoring !== null) {
      // **A move the return owns is still written.** Its placement is a
      // machine move like any other, and "every move is written" is how a
      // reader of the log tells a jump from a scroll - skipping these frames
      // made a return the one stretch with no record at all.
      noteScrollMove({
        from: movedFrom,
        to: offset,
        height: viewport?.scrollHeight ?? 0,
        room: viewport?.clientHeight ?? 0,
        shrank: false,
        rose: false,
        foot: atFoot(),
        reader: false,
        aimed: false,
        restore_owed: true,
        pin: false,
      });
      movedFrom = offset;
      return;
    }
    // The event's own direction, read before any branch moves on: a scroll
    // that came down toward the foot is the reader's return, and it arms no
    // up-capable wheel token at all - the maintainer's own gesture is "scroll up and
    // come back down" (2026-10-11). Every event updates the tracker, the
    // pin's echo included: a pin is a write like any other move.
    const towardFoot = offset > movedFrom;
    const was = movedFrom;
    movedFrom = offset;
    // **The column's own glide is not the reader moving.** Every frame of it
    // comes back as a scroll event, and reading those as a hand would disarm
    // the follow partway through the landing the follow asked for. The last
    // frame's completion plants the pin token, so that event is the echo it
    // already knows how to read.
    if (glideStop !== null) {
      // **A write the glide did not make is someone else's move.** The
      // reader's own gesture is heard separately - `arm` and `aim` stop the
      // glide before their own event arrives - so a foreign write here is a
      // machine move: the list's own correction, a restore, a click on a
      // dispatch. **It is still the column's landing, though**: the reader
      // asked to come back, and a layout correction half way through does not
      // take that back. The glide stops, the move's offset stands, and a
      // column still standing to land takes the foot again from there - the
      // alternative strands a reader mid-travel with the follow switched off
      // by a correction they never made.
      if (Math.abs(offset - glideAt) > FOOT_QUANTUM) {
        stopGlide();
        if (pinning()) land();
        lastSeen = {
          content: viewport?.scrollHeight ?? 0,
          room: viewport?.clientHeight ?? 0,
        };
        return;
      }
      lastSeen = {
        content: viewport?.scrollHeight ?? 0,
        room: viewport?.clientHeight ?? 0,
      };
      return;
    }
    // **An event at the pin's own landing spot is its echo, and reading the
    // layout back for it is the per-frame cost issue #1710 measured.** A
    // write is a scroll, so every pin comes back as an event the reader did
    // not cause; the token is consumed once, and a write of the value it
    // already holds sets none at all, so a reader's own scroll to that
    // offset later is read like any other.
    if (pinEcho !== null) {
      const written = pinEcho;
      // Consumed OR cleared by every event: only the event that comes back
      // immediately is the echo, and anything else the reader did in between
      // takes the token away - a real scroll to the same offset later is
      // read like any other.
      pinEcho = null;
      if (offset === written.at) {
        // **The pin is the machine move a reader most often feels**, so it is
        // written before the echo's own early return. **The token carries the
        // sizes the pin landed in** - the same pair the write left in
        // `lastSeen`, so the record agrees with the next event's comparison -
        // and no layout read is added: the pin sites already had both
        // numbers.
        noteScrollMove({
          from: was,
          to: offset,
          height: written.height,
          room: written.room,
          shrank: false,
          rose: false,
          foot: written.foot,
          reader: false,
          aimed: false,
          restore_owed: owed !== null,
          pin: true,
        });
        // **The echo still carries the reach ask.** No reader moved, so none of
        // the reader-state machinery below is the echo's to run - but a landing
        // that puts the foot inside the near-top reach is an event the ask rode
        // in the base app, and a history shorter than the room would otherwise
        // never ask for what is above it. **The entry's own pin echo is the
        // one exception** (`entering`): it is the machine's event, not a
        // reader's, and the lift runs the ask it refuses. **The echo's ask is
        // automatic**, so it goes through the fill's trim guard: a trim cut
        // left standing is not re-asked by the machine.
        if (offset < REACH && !entering) fillOlder(pageTurns());
        return;
      }
    }
    // **The very end, with no reading threshold.** A reader a few pixels short
    // of it is mid-line, and a tolerance here is a column that moves under them
    // - the clamp in the view this client replaced re-engaged its follow only
    // at `scroll_offset >= max_scroll` for exactly this reason.
    //
    // Nothing is owed to arithmetic either: both sides are the element's own
    // numbers, and the clamp makes them meet at the foot - swept over whole
    // and fractional heights at device pixel ratios 1 to 3, the gap is 0 in
    // WebKit and Chromium alike (CSS `zoom` past 1 is the one divergence
    // found, and nothing here zooms the column) - so a tolerance could only
    // re-arm the follow for a reader who has moved off it.
    //
    // **And only a reader who has moved may switch it off.** A pin fires a
    // scroll event of its own, and the foot can settle past the height one
    // asked for: both read as the reader back above the foot with nothing
    // moving them, and disarming there is a column stuck where it opened.
    //
    // **And a size change is not a reader moving either, which is the harder
    // half.** A row corrected to its drawn height takes height out of the
    // column, the browser clamps the reader down with the content, and THAT
    // fires a scroll event landing at the foot - so a resize that re-armed the
    // follow through the observer re-armed it here as well, and a reader who
    // scrolled away was carried back by whatever arrived. The foot at the last
    // event is what tells the two apart, and the rule is the next paragraph's.
    //
    // **Only a foot coming UP can be a clamp.** Content arriving moves the
    // foot away and leaves the reader exactly where they are, so an event
    // after one is the reader's own; the foot closing on them - content
    // corrected shorter, or the column taking room as the composer below
    // collapses - is the browser moving them rather than them moving.
    const height = viewport?.scrollHeight ?? 0;
    const room = viewport?.clientHeight ?? 0;
    const shrank = height < lastSeen.content;
    const rose = height - room < lastSeen.content - lastSeen.room;
    // **Whether this event's own layout moved** - a row corrected, the dock
    // taking room for a prompt and giving it back when the prompt is
    // answered. A move that arrives with the layout changed is the column
    // carrying the reader, not the reader moving: the correction puts the
    // offset wherever the browser lands it, and a hand on the column at that
    // moment is a coincidence, not a cause.
    const laidOut = height !== lastSeen.content || room !== lastSeen.room;
    lastSeen = { content: height, room };
    const foot = atFoot();
    const byReader = readerMoved();
    const aimed = aimedAtFoot();
    /** Whether the reader stood at the foot before this event moved them. */
    const wasFoot = footHeld;
    // **Where the reader is now, for the pin's next decision.** Only a move
    // moves it: a size change moves the foot under a reader standing still,
    // and the follow is what absorbs that. A few pixels above the end is the
    // notch a row's measurement leaves, not a place of their own.
    if (offset !== was) footHeld = height - offset - room <= FOOT_NEAR;
    // **Every move is written, flagged.** A machine move has no other record -
    // the draw says where the list stands and never that the reader was
    // carried - and the flags are what separate it from the reader's own: a
    // filter for `reader: false && aimed: false` is the one worth reading.
    noteScrollMove({
      from: was,
      to: offset,
      height,
      room,
      shrank,
      rose,
      foot,
      reader: byReader,
      aimed,
      restore_owed: owed !== null,
      pin: false,
    });
    // **A layout move is not the reader leaving.** The browser's own scroll
    // anchoring shifts the offset toward the foot when rows above measure,
    // and a correction can as easily carry a following column a few tens of
    // pixels AWAY from it - a row measured shorter, the dock taking room.
    // Both are the column moving under the reader, and a following column
    // goes back rather than adopt either displacement: the reader stood at
    // the foot (`wasFoot`), the follow is on, the event's own layout moved
    // (`laidOut`), and no hand made the move. The old `towardFoot` term kept
    // only the shift toward the end, which left the away case to the disarm
    // below - and there a machine move of more than `DISARM_SLACK` switched
    // the follow off and parked the reader just above the foot, the way back
    // drawn over a column that never left it (#2970). `!footHeld` is this
    // event's landing: a landing inside the notch already counts as holding
    // the foot, so a re-land there would write the exact foot and move a
    // reader the column has just treated as standing at it. No shrink term:
    // a net shrink with an anchoring shift can still leave a following
    // column short - a pin held at the model end does - and landing the foot
    // again is the right recovery there. `restoring` is a return still
    // placing its reader, not a foot to land.
    // **A down gesture does not explain a move AWAY from the foot.** The
    // reader's aim is toward the end; a layout that carries them up while
    // their aim is live is still the layout's move, and skipping the arm for
    // every aimed event parked a following reader inside the aim's own
    // window (#2970). Only an event moving the way their hand pointed is
    // theirs to leave alone.
    if (
      wasFoot &&
      held.following &&
      laidOut &&
      !footHeld &&
      !byReader &&
      (!aimed || !towardFoot) &&
      restoring === null
    ) {
      land(true);
      return;
    }
    if (foot) {
      // **A return that lands at the foot re-arms, whatever the size did.**
      // (The reasons below are the exact-foot arm's; the notch arm that
      // follows shares them.)
      // The clamp skip exists for a foot that closed on the reader, and their
      // down-scroll can carry one in the SAME event - a row settling from the
      // estimate to its drawn height corrects the content shorter exactly as
      // their scroll lands - so the re-arm was swallowed and, with nothing
      // left to fire another event, the way-back arrow stuck at the foot until
      // pressed (the maintainer, 2026-10-11, "even if there is nothing to scroll"). Three
      // things make such an event theirs: a hand heard just before it either
      // way - an up gesture, a touch or a bar press, or a down gesture, which
      // aims at the foot and arms no up-token - or the event's own direction,
      // the offset moving TOWARD the foot, which is their gesture ("scroll up
      // and come back down", a down-scroll that can fire after the window has
      // closed). A clamp that moved them nowhere or away stays the layout's,
      // and the away-from-foot branch is untouched.
      if (!rose || byReader || aimed || towardFoot) {
        working?.following(true);
        // The reader is back at the latest: the older stretch behind them is
        // what the window gives up.
        settleWindow();
        // The foot is where a following reader wants to be, so the place they
        // held on the way there is done with.
        anchor = null;
        rememberPlace();
      }
    } else if (
      // **The notch resumes the follow, not only the exact end.** A reader who
      // comes back within `FOOT_NEAR` of the bottom is at the latest as far as
      // the column's own gate is concerned (`footHeld` above), and leaving the
      // follow off there strands them: the next append could not land and the
      // badge would keep counting over a reader who is all but at the foot.
      // **The move has to be the READER'S**: a hand heard, or a gesture
      // aiming at the foot. A machine move that happens to land there - the
      // pin's own echo, a layout correction - is the column's, and re-arming
      // on it would turn a reader away from the foot back into a follower.
      // **And it has to be a move**: a fresh list reports its own start as an
      // event at zero, which is neither a reader arriving nor a foot.
      offset !== was &&
      footHeld &&
      !held.following &&
      (byReader || aimed)
    ) {
      working?.following(true);
      settleWindow();
      anchor = null;
      rememberPlace();
      // The place was just given up, so the capture below must not take a new
      // one from this event's own offset.
      return;
    }
    // `placed` is where the last pin left the reader; before any pin has
    // run it is unknown, and a reader above the foot is above it whatever
    // that number is - so the comparison falls back to any upward move
    // rather than never disarming, which left the way-back hidden on a
    // column that had not pinned yet (the maintainer, 2026-10-03).
    //
    // **And an event nobody made may not switch the follow off.** A move the
    // event's own layout made is the column carrying the reader, at whatever
    // distance, and reading one as the reader's move parked a following
    // column just above the foot: the way back drawn over a column that never
    // left the end, its follow off until their own hand (#2970). Where the
    // layout is unchanged, the old allowance stands: a nudge inside
    // `DISARM_SLACK` counts only with the reader's own wheel, touch or key
    // heard just before it, and a move past it is theirs.
    else if (byReader || !laidOut) {
      const slack = byReader ? 0 : DISARM_SLACK;
      if (offset < (placed ?? Infinity) - slack) working?.following(false);
    }
    // **A reader away from the foot has a place, and this is where it is read.**
    // Their own scroll is the one moment the page is where they put it, so the
    // row under their top edge is what the column holds their place by from
    // here on. Read off this event's own arithmetic rather than the record:
    // the record's follow flag is the fold's, this disarm publishes at once,
    // and a STREAM fold that engages the follow - a prompt frame - lands a
    // painted frame later - so a capture that read the record would depend on
    // which side of that timing it caught.
    if (!foot) {
      if (captureAnchor()) owed = null;
      // **A jump can outrun the list's window.** The capture reads the rows
      // the last window left drawn, finds none under the edge, and asks again
      // once the list has re-windowed.
      else retryCapture();
    }
    // **The reach ask is automatic unless the reader's own hand asked for it.**
    // A machine move - a clamp, a tail landing, a list correction that leaves
    // the offset near the top - goes through the fill's trim guard so a trim
    // cut is not re-asked; a scroll the reader's own input caused keeps the
    // pull that pays a standing cut once.
    if (offset < REACH) {
      if (byReader || aimed) loadOlder(pageTurns());
      else fillOlder(pageTurns());
    }
  }

  /**
   * How many turns the reader's own pull asks for: a screen and a half of
   * this column's own median turn.
   *
   * **Measured, not assumed**: the median is what the column has watched its
   * rows measure, so the same rule gives three turns on a seat of long
   * transcript reads and eleven on a seat of short ones - and the landing
   * jumps by about a screenful either way. The ceiling and the floor are
   * both the ask's (`Chat#ask`), which every caller crosses: this returns the
   * measured size and leaves the wire's limits in one place.
   */
  function pageTurns(): number {
    const median = rowSizes.median();
    const room = viewport?.clientHeight ?? 0;
    if (median === undefined || room <= 0) return MORE_TURNS;
    return Math.round((room * PAGE_VIEWPORTS) / median);
  }

  /**
   * Ask the page again from a refused conversation's retry control.
   *
   * The refusal belongs to the ask, not to the conversation, and the Retry
   * control is drawn for a refused conversation that draws no rows (zero
   * turns, or held turns folding to no rows), so this is the reader's door
   * back to the page. It re-asks the refused read - the floor cursor for a
   * zero-turn window above a floor or an adopted-floor walk still owed, the
   * refused older cursor when the refused read was older, the newest page
   * otherwise (`Chat#retryRefused`). The ask is a column ask, so `outstanding`
   * draws its working state and the landing or refusal settles it.
   */
  function retryRefused(): void {
    const chat = working;
    if (chat === null || !chat.retryRefused()) return;
    const node = holdBox;
    if (node !== null && node.contains(document.activeElement)) {
      retryFocusOwed = true;
      node.focus();
    }
    chat.markColumnAsk();
    outstanding += 1;
  }

  /**
   * Ask for the turns above, holding the reader's place while they arrive.
   *
   * **The count is the caller's**: the reader's own pull is sized by what the
   * column has measured (`pageTurns`), while the two walks - the dispatch
   * chase and the compaction jump - keep the protocol's full page, because
   * their pages land on the way to a place the reader asked to go and a small
   * page would turn a far jump into dozens of round trips.
   *
   * **The count here is only what the loading line and the restore read.** The
   * list is not handed it: the compensation belongs to the landing, the change
   * that moves the head, and it comes with that change (see `shift`). An ask
   * that never went arms nothing, because no change follows it.
   */
  function loadOlder(turns: number): boolean {
    const chat = working;
    if (chat === null || chat.older(turns) !== true) return false;
    // **The ask is the column's own**, marked before any answer can land so
    // its settlement is the one that drains `outstanding`.
    chat.markColumnAsk();
    outstanding += 1;
    return true;
  }

  /**
   * Ask for the turns above from the automatic fill, which stops on a page
   * the trim just dropped (`Chat#automaticOlder`). The column ask is marked
   * only when the fill actually asked.
   */
  function fillOlder(turns: number): boolean {
    const chat = working;
    if (chat === null || chat.automaticOlder(turns) !== true) return false;
    // **The ask is the column's own**, marked before any answer can land so
    // its settlement is the one that drains `outstanding`.
    chat.markColumnAsk();
    outstanding += 1;
    return true;
  }
</script>

{#if (waking || spawning) && held.turns.length === 0}
  <!-- Each state below is the column in that state, so each carries the
       column's own rules: without them the copy is the one thing on the page
       drawn at no padding and no gutter, while the list beside it is not. -->
  <div class="conv" {@attach holdBoxAttach}>
    <!-- **Every narrative hold is the composer band's**, one draw with only
         the text changing: a seat coming up says so there, on either side of
         the roster noticing (a spawn the core is running, or the
         orchestrator's own this page dispatched), and a thread's seat with
         no spawn coming says
         `not running` there too. This column draws nothing for either state.
         **A wake with history in hand draws the history instead** (the maintainer,
         2026-10-12): the server answers a sleeping seat's own transcript, so
         the page lands while the spawn is still in flight - and the waking
         line is for a seat with nothing to draw yet, not a cover over a
         conversation already loaded, which is why this branch is empty-turns
         only. -->
  </div>
{:else if held.refused !== null && held.turns.length === 0}
  <!-- A refusal with nothing drawn under it is the column in that state. With
       turns held it is a line above them instead, because the refusal belongs
       to the ask rather than to the conversation - replacing the list would
       take the reader's own history away and unmount the thing whose scroll
       asks again. The zero-turn state draws no list, so its retry control is
       the reader's own door to ask the page again; a reopen re-asks too.
       While that ask is in flight the prior refusal gives way to a working
       line and the control is disabled, so an identical refusal landing after
       it reads as a fresh answer rather than no response at all. -->
  <div class="conv" {@attach holdBoxAttach}>
    <p class="hold off">
      {#if retrying}
        <span role="status">Retrying…</span>
      {:else}
        This forge would not answer for this conversation: {held.refused}
      {/if}
      <button class="chip" type="button" onclick={retryRefused} disabled={retrying}>Retry</button>
    </p>
  </div>
{:else if !held.loaded}
  <!-- Connected, and the first page has not come back. **The band says the
       wait** - every narrative state speaks there - so the column draws no
       line of its own. A send still on its way draws in the pile above the
       box, which is the one home it has until the core answers. -->
  <div class="conv" {@attach holdBoxAttach}></div>
{:else if floorWaiting(held)}
  <!-- A window above a floor, not an empty seat: the below-floor read is on
       its way and the band draws the read wait. The settled empty branches
       below are for an empty seat or turns that draw no rows. -->
  <div class="conv" {@attach holdBoxAttach}></div>
{:else if rows.length === 0 && held.refused !== null}
  <!-- A refusal over held turns that fold to no rows: the server's words
       still draw, as they do above a list, with the reader's retry door as in
       the zero-turn refusal state. Its own branch gives the hold box its own
       attachment, so clearing the refusal unmounts this box and hands focus
       back to the hold branch that replaces it. -->
  <div class="conv" {@attach holdBoxAttach}>
    <p class="hold off">
      {#if retrying}
        <span role="status">Retrying…</span>
      {:else}
        This forge would not answer for this conversation: {held.refused}
      {/if}
      <button class="chip" type="button" onclick={retryRefused} disabled={retrying}>Retry</button>
    </p>
    <!-- Held turns that all fold to zero rows (a page of sub-agent frames,
         or the wire's no-turn fallback) are no list item at all: the column
         says so rather than drawing a blank pane. The Retry control recovers
         the page. -->
    <div class="hold">
      Nothing to show here
      <span class="sub">this conversation's turns draw no chat rows</span>
    </div>
  </div>
{:else if rows.length === 0}
  <div class="conv" {@attach holdBoxAttach}>
    {#if held.turns.length === 0}
      <div class="hold">
        Nothing said yet
        <span class="sub">this seat has no history: what is said here starts it</span>
      </div>
    {:else}
      <!-- Held turns that all fold to zero rows (a page of sub-agent frames,
           or the wire's no-turn fallback) are no list item at all: the column
           says so rather than drawing a blank pane. The fill still runs and
           asks for the page above while a cursor remains. -->
      <div class="hold">
        Nothing to show here
        <span class="sub">this conversation's turns draw no chat rows</span>
      </div>
    {/if}
    {#if outstanding > 0}
      <div class="older-loading" role="status">Loading older messages…</div>
    {/if}
  </div>
{:else}
  {#if held.refused !== null}
    <!-- The server's own words for the ask that failed, said beside the rows
         it did not replace: the list stays mounted, so the reader keeps their
         place and their next scroll to the top asks again. -->
    <p class="refused">This forge would not answer for this conversation: {held.refused}</p>
  {/if}
  <!-- The list draws its own scroll viewport, so the sheet's `.conv` rules go
       on that element rather than a wrapper around it: they are the column's
       padding, its scrollbar gutter and its scrollbar, and a wrapper would put
       them outside the thing that scrolls. **`display:flex` rides here as an
       inline style on purpose**: the list's own viewport style sets
       `display:block` inline (composed before this one, so this wins), and a
       class cannot beat it - without the flex column the foot anchor's auto
       margin resolves to zero on every real conversation. -->
  <!-- A key a forced re-measure moves (#2825): the list has no measure call,
       so a fresh mount is the measurement, and the mount is what re-registers
       the ResizeObserver that failed to report. -->
  {#key listKey}
    <VList
      class="conv"
      style="display:flex;flex-direction:column"
      data={rows}
      keepMounted={mountedForSeed}
      getKey={(row: ChatRow<HeldTurn>) => row.key}
      cache={cacheSeedFor(listKey)}
      itemProps={() => ({
        // **A row the list has not measured is drawn, not hidden.** virtua
        // paints the slot and sets `visibility: hidden` until a row reports its
        // height, which is the black a fast scroll meets (#2398). The style
        // rides after virtua's own, so the row is drawn at its natural height
        // on the offset the list's estimate placed it at, and the measurement
        // corrects the offsets. The foot's pin and the parked anchor both
        // absorb that correction.
        style: { visibility: 'visible' },
      })}
      {shift}
      itemSize={ROW_ESTIMATE_PX}
      onscroll={scrolled}
      {@attach scrollViewport}
      bind:this={list}
    >
      {#snippet children(row: ChatRow<HeldTurn>)}
        <!-- `data-t` names the wrapper for the turn it draws, which is how the
             foot's reservation check finds the newest row's box - the row's own
             keys ride its units, and a held turn has none. Every item of a
             taken-apart turn carries it, so a row's turn is readable wherever
             it is; `data-tend` marks the one that ENDS the turn, which is the
             only item whose box is the turn's foot. -->
        <div
          class="turn"
          class:part={row.part !== null}
          class:first={row.part?.first === true}
          class:last={row.part?.last === true}
          data-t={row.turn.key}
          data-tend={row.part === null || row.part.last ? '' : undefined}
          style:min-height={row.turn.held
            ? heldReserve(rowSizes.sizeOf(row.turn.key))
            : seedPx(row)}
          {@attach (node: HTMLElement) =>
            measureTurn(node, row.key, row.turn.key, row.part === null || row.part.last)}
        >
          <Turn
            turn={row.turn}
            part={row.part}
            {slot}
            {dispatch}
            {facts}
            carried={row.turn.key === newest ? carriedKey : null}
            onreadoutput={readOutput}
            onwatchoutput={watchOutput}
          />
        </div>
      {/snippet}
    </VList>
  {/key}
  <!-- An older page in flight, said at the column's top edge: the wheel is
       clamped at the top for as long as the ask takes, and with nothing drawn
       the column reads as a dead scroll rather than as one waiting on a
       page (#2398). It stands over the rows and takes no pointer. -->
  {#if outstanding > 0}
    <div class="older-loading" role="status">Loading older messages…</div>
  {/if}
  <!-- The way back to the foot, shown whenever the column is not pinning:
       a reader parked with the follow still on has no other door, and the
       click is the whole way back - at the foot and following again, in one
       move. -->
  {#if followShown}
    <button
      class="follow"
      type="button"
      title="back to the latest"
      aria-label={badge === 0
        ? 'back to the latest'
        : `back to the latest, ${badge >= 9 ? '9 or more' : badge} new ${
            badge === 1 ? 'turn' : 'turns'
          }`}
      style={followLift}
      onfocus={() => {
        handback = false;
        followFocused = true;
      }}
      onblur={() => (followFocused = false)}
      onclick={() => {
        // The press is a jump, so the finish the column was gliding to is not
        // the reader's: the write below takes the viewport at once.
        stopGlide();
        working?.following(true);
        settleWindow();
        anchor = null;
        rememberPlace();
        // The reader asked for the foot, so this pass is theirs to make.
        land(true);
      }}
    >
      <Icon name="down" />
      {#if badge > 0}
        <span class="n" aria-hidden="true">{badge >= 9 ? '9+' : badge}</span>
      {/if}
    </button>
  {/if}
{/if}
<!-- The waiting prompts stand in EVERY conversation state, not only under the
     list: a seat coming up, refused, not yet read or empty holds the same tree,
     tasks and watchers as one mid-turn. The strip and the box are one surface
     now, drawn by the composer - the column publishes its pinned row through
     `pinnedRow` and nothing else stands at this foot. -->
{#if queue !== undefined}{@render queue()}{/if}
