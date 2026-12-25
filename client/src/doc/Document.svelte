<script lang="ts">
  /**
   * The document viewer: one route, one document, every state drawn.
   *
   * The address is the document (the seat and its resolved path), so a
   * hand-off's Open raises this page and a thread's deep link reopens it.
   * What it draws is the read's answer: markdown as the chat's own prose,
   * text as text, a PDF in the surface's viewer, anything else as itself,
   * and a refusal in its own sentence.
   *
   * **A reviewable document draws as its rendered BLOCKS, each one a
   * comment target with a hover `+` on its own line**: a press on the block
   * comments on the whole section, a press on the `+` comments on that
   * exact line with the line first in its captured context. A plain-text
   * document has no blocks, so its rows are its lines.
   *
   * **Threads draw where this version lets them.** A `placed` server
   * landing in range places the thread; otherwise the viewer re-anchors by
   * the anchored line's content score (its first content line for a
   * markdown code block or table), then by the row at the recorded line. A
   * thread draws outdated on a content tie (in range at its captured line,
   * or past the last line collected in the end section) or on a past-the-end
   * anchor with no qualifying content match; one with nowhere to draw
   * collects at the end with the reason.
   *
   * **The door is the hand-off's answer.** The drafts are filed as one
   * review through the same commands a code review rides, and the parked
   * call is released with **approve** or **send feedback** - each with the
   * one feedback box, which is also the review's description - so the agent
   * hears the reading's result and never reads a bare done as approval.
   */
  import { onDestroy, untrack } from 'svelte';
  import { SvelteMap, SvelteSet } from 'svelte/reactivity';

  import { report, type Connection } from '../socket';
  import { mintPromptId } from '../wire/ids';
  import { DOC_PANEL_STATE, DOC_PANEL_TOKEN, goTo } from '../routes';
  import { withoutPromptState } from '../platform/prompt-state';
  import Prose from '../chat/Prose.svelte';
  import { echoes } from '../chat/echoes.svelte';
  import { subjectKey, type DocumentKind, type ServerMessage } from '../protocol';
  import { boxKey } from '../composer/box.svelte';
  import {
    bindPushToTalk,
    Dictation,
    OPEN_DRAWN_MS,
    openCapture,
    takeCounts,
    takePhase,
    takeSilenceLine,
    type TakeLine,
  } from '../composer/dictate.svelte';
  import { axesFor, deviceFor, rememberAxes, rememberDevice } from '../composer/dictation';
  import DictateControl from '../composer/DictateControl.svelte';
  import DictationPanel from '../composer/DictationPanel.svelte';
  import Field from '../composer/Field.svelte';
  import { Landing, noticeIdentity } from '../composer/landing';
  import TakeCard from '../composer/TakeCard.svelte';
  import { joined, noticeLine } from '../composer/view';
  import { askFrom, composerFrom, type Notice } from '../composer/wire';
  import HandoffAsk from '../handoff/HandoffAsk.svelte';
  import HandoffBar from '../handoff/HandoffBar.svelte';
  import { REFUSED_ANSWER, handoffTitle, type HandoffLine } from '../handoff/ask';
  import type { ReplyBox, TurnEditor, Voice } from '../review/boxes';
  import ResolvedMarker from '../review/ResolvedMarker.svelte';
  import ThreadDelete from '../review/ThreadDelete.svelte';
  import ThreadTurn from '../review/ThreadTurn.svelte';
  import { statusName } from '../review/view';
  import { deleteCommand, statusCommand, upsertCommand, withEditedTurn } from '../review/write';
  import WordsBox from '../review/WordsBox.svelte';
  import { watchSession, type SessionRead } from '../session/live';
  import { DEFAULT_AXES, type DictateAxes } from '../session/wire';
  import type { SessionSlot } from '../wire/types';
  import {
    addDraft,
    clearDrafts,
    docScope,
    docThread,
    draftsFor,
    editDraftText,
    filedReviewFor,
    forgetFiledReview,
    lineContext,
    linesOf,
    noteFiledReview,
    noteHandoffScope,
    placeThreads,
    rowsOf,
    type DocDraft,
    type DocRow,
    type DocThreadPlacement,
  } from './comments';
  import {
    adoptIntoHost,
    captureAnchor,
    collectTargets,
    markSvgBand,
    placeHtmlThreads,
    resolveHtmlTarget,
    sanitizeDocument,
    targetForNode,
    wideBlockCandidates,
    type HtmlTargetResolution,
  } from './html';
  import type { HtmlAnchor, HtmlTarget } from './html-types';
  import { placeHtmlDrafts, type DocDraftPlacement } from './draft-placement';
  import { fileDocumentDrafts, uncoveredDrafts } from './filing';
  import { watchDocument, type DocRead } from './live';
  import { isOwnDocPanelState, mintDocPanelToken, setLiveDocPanelToken } from './panel-owner';
  import Pdf from './Pdf.svelte';
  import { trackTops } from './track';

  /** One measured target rect, relative to the document body. */
  interface HtmlRect {
    top: number;
    left: number;
    width: number;
    height: number;
  }

  /** One wide block inside the shadow host that outgrows its column. */
  interface HtmlWideBlock {
    id: number;
    element: Element;
    label: string;
    top: number;
    left: number;
  }

  /** One card in the HTML track or the bottom panel: a placed thread or a draft. */
  type HtmlCard =
    | { kind: 'thread'; ordinal: number; placement: DocThreadPlacement; key: string }
    | { kind: 'draft'; ordinal: number; placement: DocDraftPlacement; key: string };

  /** Why a command was refused, as a sentence: the socket rejects with the
   *  server's own string; anything else is spoken as itself. */
  function reasonOf(why: unknown): string {
    if (typeof why === 'string' && why !== '') return why;
    if (why instanceof Error) return why.message;
    return String(why);
  }

  let {
    slot,
    path,
    reviewable,
    handoff = null,
    connection,
    dictation = false,
  }: {
    slot: SessionSlot;
    path: string;
    reviewable: boolean;
    /** The parked hand-off's id, when this route came from an ask's Open;
     *  null on a deep link, where there is no call to release. */
    handoff?: string | null;
    connection: Connection;
    /** Whether this install can dictate at all, which gates the comment
     *  box's mic - the install's own answer, read off the home. */
    dictation?: boolean;
  } = $props();

  const READING: DocRead = {
    state: 'reading',
    path: null,
    kind: null,
    bytes: null,
    reviewable: false,
    contentHash: null,
    threads: [],
    reviews: [],
    refused: null,
  };
  let held = $state<DocRead>(READING);

  $effect(() => {
    const open = connection;
    // A re-hand carries a NEW id, and that is a fresh open: the same
    // document can have changed under the reader, so the read runs again.
    void handoff;
    return watchDocument(open, slot, path, reviewable).subscribe((value) => {
      held = value;
    });
  });

  const text = $derived(held.bytes === null ? '' : new TextDecoder().decode(held.bytes));

  /** Whether this document is HTML or SVG, and what the sanitizer made of it. */
  const htmlKind = $derived(held.kind === 'html' || held.kind === 'svg' ? held.kind : null);

  /** The document content's identity: its revision when the read named one,
   *  else its bytes. A thread-only re-read leaves it unchanged, so the
   *  sanitizer and the shadow root stay put. */
  function htmlContentKey(): string | null {
    const kind = htmlKind;
    if (kind === null || held.state !== 'landed' || held.bytes === null) return null;
    const revision = held.contentHash !== null && held.contentHash !== '' ? held.contentHash : text;
    return `${kind}:${revision}`;
  }

  let sanitizedKey: string | null = null;
  let sanitizedResult: ReturnType<typeof sanitizeDocument> | null = null;
  const htmlResult = $derived.by(() => {
    const kind = htmlKind;
    const key = htmlContentKey();
    if (kind === null || key === null) return null;
    if (sanitizedKey === key && sanitizedResult !== null) return sanitizedResult;
    sanitizedKey = key;
    sanitizedResult = sanitizeDocument(text, kind);
    return sanitizedResult;
  });

  /** Drop the content-dependent layout state. */
  function resetHtmlLayout(): void {
    noteTops = new SvelteMap();
    selection = null;
    composerBox = null;
    revealPending = false;
  }

  /** The rendered HTML host, its open shadow root, its targets and overlays. */
  let bodyEl = $state<HTMLElement | null>(null);
  let htmlHost = $state<HTMLElement | null>(null);
  let htmlShadow: ShadowRoot | null = null;
  let htmlAdopted = $state(false);
  /** The host and content key the shadow root was last adopted for. */
  let adoptedHost: HTMLElement | null = null;
  let adoptedKey: string | null = null;
  let adoptedReviewable: boolean | null = null;
  let htmlTargets = $state.raw<HtmlTarget[]>([]);
  let renderedOrdinals = $state.raw<number[]>([]);
  /** The targets that draw overlay buttons: rendered ones only, while the
   *  rest stay in `htmlTargets` for placement and the track. */
  const overlayTargets = $derived(
    htmlTargets.filter((target) => renderedOrdinals.includes(target.ordinal)),
  );
  let overlayRects = $state.raw<Record<number, HtmlRect>>({});
  let wideBlocks = $state.raw<HtmlWideBlock[]>([]);
  let selectedOrdinal = $state<number | null>(null);
  let hoverOrdinal = $state<number | null>(null);
  let cardHoverOrdinal = $state<number | null>(null);
  let cardHoverKey = $state<string | null>(null);
  const markOrdinal = $derived(cardHoverOrdinal ?? hoverOrdinal ?? selectedOrdinal);
  let composingHtml = $state.raw<HtmlTarget | null>(null);
  let composingAnchor = $state.raw<HtmlAnchor | null>(null);
  /** Whether a composer's field must take the caret when it next draws: a
   *  deliberate open or target switch sets it when the field mounts,
   *  including a landed take's reopen or replacement. A same-row switch on
   *  the mounted field focuses directly and leaves nothing pending; a
   *  revision's HTML re-resolution never sets it. An in-flow markdown/text
   *  row move carries the caret through `composerFieldFocused` instead. */
  let focusComposerPending = $state(false);
  /** Whether the caret was last in an in-flow markdown/text composer's field.
   *  Plain, not reactive: a field mount reads it once, and the listeners
   *  below write it. Every Element focus writes the flag, except focus
   *  falling to the page body or documentElement, which is skipped so a
   *  focused field removed by a row move or a reading gap leaves the caret
   *  claim for the field that remounts rather than overwriting it. A
   *  deliberate blur or click-away clears the claim through the connected
   *  field's focusout, and a window switch through the window blur. */
  let composerFieldFocused = false;
  $effect(() => {
    const inFlowComposerField = (target: EventTarget | null): target is HTMLTextAreaElement =>
      target instanceof HTMLTextAreaElement &&
      target.closest('.doc-compose') !== null &&
      target.closest('.doc-html-compose') === null;
    const onFocusIn = (event: FocusEvent): void => {
      const target = event.target;
      if (!(target instanceof Element)) return;
      if (target === document.body || target === document.documentElement) return;
      composerFieldFocused = inFlowComposerField(target);
    };
    const onFocusOut = (event: FocusEvent): void => {
      const target = event.target;
      // A focusout from the field while it is still in the document is a
      // deliberate blur (or window switch); a field removed by a row move or
      // a reading gap drops out without clearing the caret claim.
      if (inFlowComposerField(target) && target.isConnected) composerFieldFocused = false;
    };
    const onWindowBlur = (): void => {
      composerFieldFocused = false;
    };
    document.addEventListener('focusin', onFocusIn);
    document.addEventListener('focusout', onFocusOut);
    window.addEventListener('blur', onWindowBlur);
    return () => {
      document.removeEventListener('focusin', onFocusIn);
      document.removeEventListener('focusout', onFocusOut);
      window.removeEventListener('blur', onWindowBlur);
    };
  });
  /** The element the HTML composer was opened from, refocused on cancel. */
  let composerTrigger: HTMLElement | null = null;
  /** The margin track's open state, toggled by the bar's comment count. */
  let trackOpen = $state(true);
  /** The selection pill: the target it would comment on and its rect relative
   *  to the document body. */
  let selection = $state<{ ordinal: number; top: number; left: number; text: string } | null>(null);
  /** Where each HTML rail card sits in the track, by card key. */
  let noteTops = $state.raw<Map<string, number>>(new SvelteMap());
  /** The floating composer's box in the document body's coordinates. */
  let composerBox = $state<{ top: number; left: number; right: number } | null>(null);
  /** Whether the open composer still owes its one nearest reveal scroll. */
  let revealPending = false;
  /** The open HTML composer, measured as its height changes: bound in the
   *  wide overlay and at the top of the narrow sheet. */
  let composerEl = $state<HTMLElement | null>(null);
  let mainEl = $state<HTMLElement | null>(null);
  let trackEl = $state<HTMLElement | null>(null);
  /** The rail card wrapper nodes by key, and the last measured heights. */
  const cardEls = new SvelteMap<string, HTMLElement>();
  const cardHeights = new SvelteMap<string, number>();
  let panelOpen = $state(false);
  let panelClosing = $state(false);
  let panelToken: string | null = null;
  let panelOrdinal = $state<number | null>(null);
  let panelEl = $state<HTMLElement | null>(null);
  let panelOpener: HTMLElement | null = null;
  let layoutWide = $state(true);
  let lastLayoutWide = true;
  /** The body's content-box width, read by the ResizeObserver. */
  let layoutContentWidth: number | null = null;

  /** The scope this document's comments are stored under. */
  const scope = $derived(docScope(held.path ?? path));

  $effect(() => {
    if (handoff !== null && held.path !== null) noteHandoffScope(handoff, scope);
  });

  /** The unsent comments on this document, read from the module map so they
   *  survive the viewer leaving and a second hand-off arriving. The version
   *  ticks after every mutation, because the map itself is not reactive. */
  let draftsVersion = $state(0);
  const drafts = $derived.by(() => {
    void draftsVersion;
    return draftsFor(scope);
  });

  /** The document's own lines, the numbering a comment anchors by. */
  const lines = $derived(linesOf(text));

  /** The comment targets: rendered blocks for markdown, lines for text. */
  const rows = $derived(
    htmlKind !== null ? [] : held.kind === 'text' ? rowsOf(text, 'text') : rowsOf(text, 'markdown'),
  );

  /**
   * Every thread where this version lets it draw: a `placed` server landing
   * in range places the thread; an outdated, out-of-range or absent landing
   * falls to the viewer's re-anchor by the anchored line's content score
   * (its first content line for a fence/table block), then by the row at the
   * recorded line. HTML and SVG threads are placed by the client against
   * the rendered DOM, key first then the scored quote.
   */
  const placements = $derived.by((): DocThreadPlacement[] => {
    if (htmlKind !== null) {
      return placeHtmlThreads(held.threads, htmlTargets).map((spot) => ({
        thread: spot.thread,
        line: spot.ordinal,
        movedFrom: spot.movedFrom,
        stale: spot.stale,
        why: spot.why === '' ? null : spot.why,
      }));
    }
    return placeThreads(held.threads, rows, lines, held.kind === 'text' ? 'text' : 'markdown');
  });

  /** The HTML/SVG drafts in this scope, drawn as drafted rail rows. */
  const htmlDrafts = $derived(drafts.filter((draft) => draft.html !== undefined));

  /** Where each HTML/SVG draft currently places against the rendered targets. */
  const htmlDraftPlacements = $derived(
    htmlKind !== null
      ? placeHtmlDrafts(drafts, htmlTargets, held.path ?? path)
      : ([] as DocDraftPlacement[]),
  );
  /** Drafts whose anchor still matches a target in this version. */
  const placedDrafts = $derived(
    htmlDraftPlacements.filter(
      (spot): spot is DocDraftPlacement & { ordinal: number } => spot.ordinal !== null,
    ),
  );
  /** Drafts whose anchor no longer matches any target. */
  const unplaceableDrafts = $derived(htmlDraftPlacements.filter((spot) => spot.ordinal === null));

  /** The store echoes a draft back as a thread with the same id. The shelf
   *  row is the one that draws only while a row would hold it; past the last
   *  row the echo is the only one left. HTML and SVG echo by id alone: the
   *  echo can move or lose its place, and it is still the draft's own. */
  const draftIds = $derived.by(() => {
    if (htmlKind !== null) {
      return new Set(htmlDrafts.map((draft) => draft.id));
    }
    return new Set(
      drafts.filter((draft) => rows.some((row) => holdsDraft(row, draft))).map((draft) => draft.id),
    );
  });
  const placed = $derived(
    placements.filter((spot) => spot.line !== null && !draftIds.has(spot.thread.id)),
  );
  const unplaceable = $derived(
    placements.filter((spot) => spot.line === null && !draftIds.has(spot.thread.id)),
  );

  /** The target label a card names, falling back to its ordinal. */
  function targetLabel(ordinal: number): string {
    return htmlTargets.find((target) => target.ordinal === ordinal)?.label ?? `line ${ordinal}`;
  }

  /** The accessible name a rail or panel card carries: a target that draws
   *  no overlay (closed details or a zero-rect phantom) says so, and its
   *  press reveals what it can. */
  function cardLabel(ordinal: number): string {
    return renderedOrdinals.includes(ordinal)
      ? `Show ${targetLabel(ordinal)} on the page`
      : `Show ${targetLabel(ordinal)} on the page (hidden in this view)`;
  }

  /** Track and panel cards: ordered by target ordinal, then creation. */
  const htmlCards = $derived.by((): HtmlCard[] => {
    if (htmlKind === null || !held.reviewable) return [];
    const threads = placed
      .filter((spot): spot is DocThreadPlacement & { line: number } => spot.line !== null)
      .sort((a, b) => a.line - b.line || a.thread.created_at.localeCompare(b.thread.created_at));
    const cards: HtmlCard[] = [];
    for (const spot of threads) {
      cards.push({
        kind: 'thread',
        ordinal: spot.line,
        placement: spot,
        key: `t-${spot.thread.id}`,
      });
    }
    for (const spot of placedDrafts) {
      cards.push({
        kind: 'draft',
        ordinal: spot.ordinal,
        placement: spot,
        key: `d-${spot.draft.id}`,
      });
    }
    return cards.sort(
      (a, b) => a.ordinal - b.ordinal || (a.kind === b.kind ? 0 : a.kind === 'thread' ? -1 : 1),
    );
  });

  /** The narrow panel's cards: the chosen target's, or every card. */
  const panelCards = $derived(
    panelOrdinal === null ? htmlCards : htmlCards.filter((card) => card.ordinal === panelOrdinal),
  );

  /** The count the bar's comments control names: every comment on the
   *  document, placed or not, resolved included. */
  const htmlCommentCount = $derived(
    placed.filter((spot) => spot.line !== null).length +
      placedDrafts.length +
      unplaceable.length +
      unplaceableDrafts.length,
  );

  /** **The track appears or leaves with its cards, the open state and the
   *  wide layout.** The body's width does not change when the track column is
   *  added or removed, so the body's ResizeObserver stays silent; re-measure
   *  from here. */
  let railShown = false;
  $effect(() => {
    const shown = layoutWide && trackOpen && htmlCards.length > 0;
    if (shown === railShown) return;
    railShown = shown;
    queueMeasure();
  });

  /**
   * Renders a sanitized document into the host's open shadow root and reads
   * its targets. The root is reused on every re-read, so a reply, edit or
   * delete re-adopting the same host replaces the content without throwing.
   */
  $effect(() => {
    const host = htmlHost;
    const result = htmlResult;
    const reviewable = held.reviewable;
    if (host === null || result === null) {
      htmlShadow = null;
      htmlAdopted = false;
      adoptedHost = null;
      adoptedKey = null;
      adoptedReviewable = null;
      htmlTargets = [];
      renderedOrdinals = [];
      wideBlocks = [];
      overlayRects = {};
      selectedOrdinal = null;
      panelOrdinal = null;
      hoverOrdinal = null;
      cardHoverOrdinal = null;
      cardHoverKey = null;
      resetHtmlLayout();
      return;
    }
    const key = htmlContentKey();
    if (
      adoptedHost === host &&
      adoptedKey === key &&
      adoptedReviewable === reviewable &&
      htmlShadow !== null
    ) {
      return;
    }
    resetHtmlLayout();
    const root = adoptIntoHost(host, result);
    htmlShadow = root;
    if (root === null) {
      htmlAdopted = false;
      adoptedHost = null;
      adoptedKey = null;
      adoptedReviewable = null;
      htmlTargets = [];
      renderedOrdinals = [];
      wideBlocks = [];
      overlayRects = {};
      selectedOrdinal = null;
      panelOrdinal = null;
      hoverOrdinal = null;
      cardHoverOrdinal = null;
      cardHoverKey = null;
      resetHtmlLayout();
      return;
    }
    adoptedHost = host;
    adoptedKey = key;
    adoptedReviewable = reviewable;
    htmlAdopted = true;
    if (reviewable !== true) {
      htmlTargets = [];
      renderedOrdinals = [];
      wideBlocks = [];
      overlayRects = {};
      selectedOrdinal = null;
      panelOrdinal = null;
      hoverOrdinal = null;
      cardHoverOrdinal = null;
      cardHoverKey = null;
      resetHtmlLayout();
      return;
    }
    const previous = htmlTargets;
    const targets = collectTargets(root);
    htmlTargets = targets;
    selectedOrdinal = remapSelected(selectedOrdinal, previous, targets);
    panelOrdinal = remapSelected(panelOrdinal, previous, targets);
    hoverOrdinal = null;
    cardHoverOrdinal = null;
    cardHoverKey = null;
    readLayoutWide();
    measureAll(targets);
  });

  /** Resolve a composer's target against the current target list: identity
   *  first, then its key (preferring a quote match among duplicate keys),
   *  then its quote, each through the shared resolver so composer and
   *  placement use one scorer and one tie policy. */
  function resolveComposingTarget(
    at: HtmlTarget,
    anchor: HtmlAnchor | null,
    targets: readonly HtmlTarget[],
  ): HtmlTargetResolution {
    const same = targets.find((target) => target === at);
    if (same !== undefined) return { kind: 'matched', target: same };
    const quote = anchor?.quote ?? at.quote;
    if (at.key !== null) {
      const keyed = targets.filter((target) => target.key !== null && target.key === at.key);
      if (keyed.length > 0) {
        const matching = keyed.filter((target) => target.quote === quote);
        return resolveHtmlTarget(targets, matching.length > 0 ? matching : keyed, anchor);
      }
    }
    return resolveHtmlTarget(
      targets,
      targets.filter((target) => target.quote === quote),
      anchor,
    );
  }

  /** Carry an active or panel ordinal across a content revision by its
   *  target's anchor, clearing it when the target is gone or ambiguous. */
  function remapSelected(
    ordinal: number | null,
    previous: readonly HtmlTarget[],
    next: readonly HtmlTarget[],
  ): number | null {
    if (ordinal === null) return null;
    const old = previous.find((target) => target.ordinal === ordinal);
    if (old === undefined) return null;
    const anchor = captureAnchor(old, previous);
    const found = resolveComposingTarget(old, anchor, next);
    return found.kind === 'matched' ? found.target.ordinal : null;
  }

  /** **The composer's anchor belongs to the revision it was captured on.**
   *  A content revision re-adopts the document and rebuilds its targets; the
   *  open composer re-resolves its target by identity, then by key, then by
   *  its scored quote, recaptures the anchor, and closes only when no
   *  candidate matches. A tie between duplicate candidates keeps the box
   *  open on the target it was opened on - placement refuses to choose among
   *  tied candidates, and the composer keeps the reader's draft rather than
   *  closing or moving it to an arbitrary match. An active take's captured
   *  target and ordinals follow the same re-resolution only while the open
   *  composer is the take's own box (`takeAt === at`); a foreign composer at
   *  the take's stale ordinal never rewrites the take's binding, so a
   *  revision that renumbers the block does not cancel the live take. */
  $effect(() => {
    const at = composingHtml;
    const result = htmlResult;
    if (at === null || result === null) return;
    const targets = htmlTargets;
    const anchor = composingAnchor;
    const found = resolveComposingTarget(at, anchor, targets);
    if (found.kind === 'missing') {
      closeComposer();
      return;
    }
    if (found.kind === 'tied' || found.target === at) return;
    const nextAnchor = captureAnchor(found.target, targets);
    if (takeAt === at) {
      takeAt = found.target;
      takeAnchor = nextAnchor;
      if (takeIn === at.ordinal) takeIn = found.target.ordinal;
      if (takeLine === at.ordinal) takeLine = found.target.ordinal;
    }
    composingHtml = found.target;
    composing = { row: found.target.ordinal, line: found.target.ordinal, target: 'block' };
    composingAnchor = nextAnchor;
  });

  /** **A landed kind change on the same path is another document.** A re-read
   *  of the same address that answers a different document kind swaps the
   *  whole body under the page without an address change, so every bit of
   *  state captured on the old kind - an HTML composer, an edit box or take,
   *  a composer take - is reset when the new kind lands. The first landed
   *  read records its kind; a reading gap in between leaves the last landed
   *  kind standing. */
  let lastLandedKind: string | null = null;
  $effect(() => {
    const state = held.state;
    const kind = held.kind;
    if (state !== 'landed') return;
    let key = 'none';
    if (typeof kind === 'string') key = kind;
    else if (kind !== null) key = `other:${kind.other}`;
    if (lastLandedKind === null) {
      lastLandedKind = key;
      return;
    }
    if (lastLandedKind === key) return;
    lastLandedKind = key;
    untrack(() => {
      resetDocumentState();
    });
  });

  /** **The markdown/text composer's anchored line belongs to the revision it
   *  was opened on.** A content revision re-resolves its row by the captured
   *  line text, moves the box onto the row that holds it, and closes the box
   *  - cancelling its own unsubmitted take - when no row resolves. The
   *  take's binding follows its own row by identity only: a foreign composer
   *  opened at the take's stale ordinal leaves the take alone, and a take on
   *  a row whose line is edited in place keeps its captured text in step.
   *  Every write is guarded so the effect converges. A reading gap or a
   *  refusal leaves the box and its take alone, so it cannot close either;
   *  the effect re-resolves when the rows return, and a landed change to
   *  another document kind resets the box and take through
   *  `resetDocumentState`. */
  $effect(() => {
    if (htmlKind !== null || (held.kind !== 'markdown' && held.kind !== 'text')) return;
    const at = composing;
    if (at === null) return;
    void rows;
    void lines;
    const row = findTakeRow(at.line, composingLineText);
    if (row === null) {
      const live = dictate.take;
      // The take belongs to this box only when its own line, text and target
      // are the ones this composer was opened on: a foreign composer sitting
      // at the take's stale ordinal does not own it.
      const owns =
        typeof takeIn === 'number' &&
        takeIn === at.row &&
        takeLine === at.line &&
        takeLineText === composingLineText &&
        takeTarget === at.target;
      if (owns) {
        if (dictate.opening || (live !== null && !live.submitted)) {
          landing.drop();
          dictate.act('cancel');
        }
        forgetTake();
      }
      composing = null;
      composingLineText = null;
      composingHtml = null;
      composingAnchor = null;
      composerTrigger = null;
      commentText = '';
      selectedOrdinal = null;
      revealPending = false;
      focusComposerPending = false;
      composerFieldFocused = false;
      clearComposerState();
      // Only the composer's own settings panel went with the box; an edit box's
      // panel is still its box's.
      if (!pressedEdit && !pressedFeedback) dictate.panel = false;
      return;
    }
    const nextText = lines[row.line - 1]?.text ?? null;
    if (composingLineText !== nextText) composingLineText = nextText;
    // The take is bound to this box only when the take's own row resolves to
    // the row this composer followed: a foreign composer opened at the take's
    // stale ordinal never rewrites the take's binding.
    const takeRow =
      typeof takeIn === 'number' ? findTakeRow(takeLine ?? takeIn, takeLineText) : null;
    const bound = takeRow !== null && takeRow.line === row.line && takeTarget === at.target;
    if (at.row !== row.line || at.line !== row.line) {
      composing = { row: row.line, line: row.line, target: at.target };
    }
    if (bound) {
      if (takeIn !== row.line) takeIn = row.line;
      if (takeLine !== row.line) takeLine = row.line;
      if (takeLineText !== nextText) takeLineText = nextText;
    }
  });

  /** The one marked HTML/SVG target: an attribute, the SVG band rect and an
   *  inline !important band on HTML, which beats every author stylesheet
   *  rule including the author's own important ones. */
  let banded: HTMLElement | null = null;
  function clearBandStyle(): void {
    if (banded === null) return;
    banded.style.removeProperty('background-color');
    banded.style.removeProperty('box-shadow');
    banded = null;
  }
  $effect(() => {
    if (held.reviewable !== true) return;
    const mark = markOrdinal;
    for (const target of htmlTargets) {
      if (target.ordinal === mark && target.element instanceof HTMLElement) {
        target.element.setAttribute('data-forge-active', '');
      } else {
        target.element.removeAttribute('data-forge-active');
      }
    }
    const marked = htmlTargets.find((target) => target.ordinal === mark) ?? null;
    markSvgBand(htmlShadow ?? document, marked === null ? null : marked.element);
    if (banded !== null && banded !== marked?.element) clearBandStyle();
    if (marked !== null && marked.element instanceof HTMLElement) {
      const over =
        marked.element.closest(
          ':is(.d-tldr, .d-callout, .d-kpi, .d-step, .d-figure, .d-code, details)',
        ) !== null;
      const tint = over ? 'var(--doc-s3)' : 'var(--doc-s2)';
      marked.element.style.setProperty('background-color', tint, 'important');
      if (!marked.element.matches('tr, td, th')) {
        marked.element.style.setProperty('box-shadow', `0 0 0 4px ${tint}`, 'important');
      }
      banded = marked.element;
    }
  });

  /** A hovered card that leaves the list - deleted, or unplaced by a
   *  revision - takes its hover mark with it, and so does one whose rail or
   *  sheet is hidden: the cards stay in state after the surface closes, so
   *  the shown state is part of whether the mark survives. The card key
   *  names the exact card, so a sibling at the same ordinal does not inherit
   *  its hover. */
  $effect(() => {
    if (cardHoverOrdinal === null && cardHoverKey === null) return;
    const shown = layoutWide ? trackOpen && htmlCards.length > 0 : panelOpen;
    const survived =
      shown &&
      (cardHoverKey !== null
        ? htmlCards.some((card) => card.key === cardHoverKey)
        : htmlCards.some((card) => card.ordinal === cardHoverOrdinal));
    if (survived) return;
    cardHoverOrdinal = null;
    cardHoverKey = null;
  });

  /** Hover provenance: one real pointer movement, a focused marker, or a
   *  hovered card moves the mark; scroll, pointer leave and blur clear it. */
  $effect(() => {
    const host = htmlHost;
    if (held.reviewable !== true || htmlKind === null || host === null) return;
    let lastPointer: { x: number; y: number } | null = null;
    const clearHover = (): void => {
      if (hoverOrdinal !== null) hoverOrdinal = null;
      if (cardHoverOrdinal !== null) cardHoverOrdinal = null;
      if (cardHoverKey !== null) cardHoverKey = null;
    };
    const leave = (): void => {
      clearHover();
      lastPointer = null;
    };
    const onMove = (event: PointerEvent): void => {
      if (event.pointerType === 'touch') return;
      if (
        lastPointer !== null &&
        lastPointer.x === event.clientX &&
        lastPointer.y === event.clientY
      ) {
        return;
      }
      lastPointer = { x: event.clientX, y: event.clientY };
      let card: number | null = null;
      let cardKey: string | null = null;
      let marker: number | null = null;
      for (const node of event.composedPath()) {
        if (!(node instanceof Element)) continue;
        const ordinal = node.getAttribute('data-ordinal');
        if (ordinal === null) continue;
        if (node.matches('.doc-html-card, .doc-html-resolved')) {
          card = Number(ordinal);
          cardKey = node.getAttribute('data-key');
          break;
        }
        if (node.classList.contains('doc-html-add')) {
          marker = Number(ordinal);
          break;
        }
      }
      const target = card === null && marker === null ? targetOfEvent(event) : null;
      cardHoverOrdinal = card;
      cardHoverKey = cardKey;
      hoverOrdinal = card !== null ? null : (marker ?? (target === null ? null : target.ordinal));
    };
    const onFocusIn = (event: FocusEvent): void => {
      const at =
        event.target instanceof Element
          ? event.target.closest('.doc-html-add[data-ordinal]')
          : null;
      if (at instanceof HTMLElement && at.dataset.ordinal !== undefined) {
        hoverOrdinal = Number(at.dataset.ordinal);
      }
    };
    const onFocusOut = (event: FocusEvent): void => {
      const at =
        event.target instanceof Element
          ? event.target.closest('.doc-html-add[data-ordinal]')
          : null;
      if (
        at instanceof HTMLElement &&
        at.dataset.ordinal !== undefined &&
        hoverOrdinal === Number(at.dataset.ordinal)
      ) {
        hoverOrdinal = null;
      }
    };
    window.addEventListener('pointermove', onMove);
    document.addEventListener('focusin', onFocusIn);
    document.addEventListener('focusout', onFocusOut);
    document.documentElement.addEventListener('pointerleave', leave);
    window.addEventListener('blur', leave);
    const canvas = bodyEl?.closest('.doc-canvas') ?? null;
    canvas?.addEventListener('scroll', clearHover, { passive: true });
    return () => {
      window.removeEventListener('pointermove', onMove);
      document.removeEventListener('focusin', onFocusIn);
      document.removeEventListener('focusout', onFocusOut);
      document.documentElement.removeEventListener('pointerleave', leave);
      window.removeEventListener('blur', leave);
      canvas?.removeEventListener('scroll', clearHover);
    };
  });

  /** Presses inside the shadow root, resolved by identity. */
  $effect(() => {
    const host = htmlHost;
    if (host === null || held.reviewable !== true) return;
    const click = (event: MouseEvent): void => {
      if (event.defaultPrevented) return;
      for (const node of event.composedPath()) {
        if (!(node instanceof Element)) continue;
        // A link is the link's and a details summary toggles its disclosure:
        // neither press also opens the target's composer.
        if (node.localName === 'a' && node.hasAttribute('href')) return;
        if (node.localName === 'summary') return;
      }
      const target = targetOfEvent(event);
      if (target === null) return;
      const sel = window.getSelection();
      if (sel !== null && !sel.isCollapsed && sel.rangeCount > 0) {
        const selected = targetForNode(htmlTargets, sel.getRangeAt(0).startContainer);
        if (selected?.ordinal === target.ordinal) return;
      }
      openHtmlComposer(target, target.element);
    };
    host.addEventListener('click', click);
    // A details opening or closing inside the shadow root changes which
    // targets draw overlays; re-measure on its capture-phase toggle.
    const root = host.shadowRoot;
    const onToggle = (): void => {
      queueMeasure();
    };
    root?.addEventListener('toggle', onToggle, true);
    return () => {
      host.removeEventListener('click', click);
      root?.removeEventListener('toggle', onToggle, true);
    };
  });

  /** A selection inside the shadow root raises the comment pill; a collapse
   *  clears it, and the canvas's own scroll clears it in the markup. */
  $effect(() => {
    const host = htmlHost;
    if (host === null || held.reviewable !== true) return;
    const fromHost = (): void => {
      readSelection();
    };
    const onSelectionChange = (): void => {
      const sel = window.getSelection();
      if (sel === null || sel.isCollapsed || sel.rangeCount === 0) selection = null;
    };
    host.addEventListener('pointerup', fromHost);
    host.addEventListener('keyup', fromHost);
    const root = host.shadowRoot;
    root?.addEventListener('pointerup', fromHost);
    root?.addEventListener('keyup', fromHost);
    document.addEventListener('selectionchange', onSelectionChange);
    return () => {
      host.removeEventListener('pointerup', fromHost);
      host.removeEventListener('keyup', fromHost);
      root?.removeEventListener('pointerup', fromHost);
      root?.removeEventListener('keyup', fromHost);
      document.removeEventListener('selectionchange', onSelectionChange);
    };
  });

  /** Re-measure the card layout and the composer overlay after the DOM that
   *  puts them on the page has landed. */
  $effect(() => {
    void htmlTargets;
    void htmlCards;
    void composing;
    void composingHtml;
    void composerEl;
    void layoutWide;
    void trackOpen;
    void panelOpen;
    void edit.draftId;
    measureAll();
  });

  /** The floating composer grows with its own contents - a take's line, the
   *  dictation panel, a hand-resized textarea - and its clamped box must
   *  follow that height, not only the open itself. */
  $effect(() => {
    const target = composerEl;
    if (target === null || typeof ResizeObserver === 'undefined') return;
    const observer = new ResizeObserver(() => {
      queueMeasure();
    });
    observer.observe(target);
    return () => observer.disconnect();
  });

  /** Re-measure when the host content shifts in place: a font or image
   *  loading inside the shadow root, or the host resizing its content. */
  $effect(() => {
    const host = htmlHost;
    void htmlAdopted;
    if (host === null) return;
    const root = host.shadowRoot;
    let disposed = false;
    const soon = (): void => {
      if (disposed) return;
      queueMeasure();
    };
    root?.addEventListener('load', soon, true);
    void document.fonts?.ready.then(soon);
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined') {
      observer = new ResizeObserver(soon);
      observer.observe(host);
    }
    return () => {
      disposed = true;
      observer?.disconnect();
      root?.removeEventListener('load', soon, true);
    };
  });

  /** Reveal a freshly placed floating composer inside the canvas: one
   *  nearest scroll runs after the measure pass has written its box and the
   *  composer node is bound, never against a stale top. */
  $effect(() => {
    // Both reactive dependencies are read before the guard so the effect
    // keeps subscribing to them: a re-measure while revealPending is false
    // would otherwise drop composerBox and a later target switch would never
    // reveal.
    const node = composerEl;
    const box = composerBox;
    if (node === null || !revealPending || box === null) return;
    revealPending = false;
    if (typeof node.scrollIntoView === 'function') node.scrollIntoView({ block: 'nearest' });
  });

  /** Resize re-measures the overlay and the wide blocks, once a frame at
   *  most. The overlay's coordinates are relative to the document body and
   *  scroll-invariant, so scrolling needs no re-measure. */
  $effect(() => {
    const reflow = (): void => {
      const before = layoutWide;
      const flipped = readLayoutWide();
      if (layoutWide !== before && composing !== null) closeComposer();
      if (flipped && panelOpen) closePanel();
      queueMeasure();
    };
    window.addEventListener('resize', reflow);
    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver !== 'undefined' && bodyEl !== null) {
      const target = bodyEl;
      layoutContentWidth = null;
      observer = new ResizeObserver((entries) => {
        const first = entries[0];
        const width = first?.contentRect?.width;
        const before = layoutWide;
        const flipped = readLayoutWide(width);
        if (layoutWide !== before && composing !== null) closeComposer();
        if (flipped && panelOpen) closePanel();
        queueMeasure();
      });
      observer.observe(target);
    }
    return () => {
      window.removeEventListener('resize', reflow);
      observer?.disconnect();
    };
  });

  /** A hardware Back closes the narrow panel, as it closes every overlay. */
  $effect(() => {
    const restore = (): void => {
      if (panelOpen && !isOwnDocPanelState(history.state, panelToken)) dropPanel();
      panelClosing = false;
    };
    window.addEventListener('popstate', restore);
    return () => window.removeEventListener('popstate', restore);
  });

  // **A remount strands nothing.** Leaving the viewer with the panel open
  // on its own history entry pops it on the way out, so it cannot swallow
  // the next Back. A buried entry is left to the shell's popstate handler,
  // which steps over any stale document-panel state it lands on; no listener
  // is left behind here for a pop that may never come.
  onDestroy(() => {
    if (panelOpen && !panelClosing && historyHoldsPanel()) history.back();
    setLiveDocPanelToken(null);
    panelToken = null;
  });

  /** The narrow panel takes the keyboard when it opens, or when it moves
   *  to another target's cards - and its composer takes the caret on a
   *  deliberate open or target switch, or on a landed take's reopen or
   *  replacement, never on a revision re-resolution. */
  let panelComposerShown = false;
  $effect(() => {
    const pending = focusComposerPending;
    if (!panelOpen) {
      panelComposerShown = false;
      return;
    }
    void panelOrdinal;
    if (composing !== null) {
      panelComposerShown = true;
      if (!pending) return;
      focusComposerPending = false;
      document
        .querySelector<HTMLElement>('.doc-html-compose textarea')
        ?.focus({ preventScroll: true });
      return;
    }
    if (panelComposerShown) {
      panelComposerShown = false;
      return;
    }
    if (panelEl !== null) panelEl.focus();
  });

  /** **A wide composer takes the caret on a deliberate open or target
   *  switch, or on a landed take's reopen or replacement, never on a
   *  revision re-resolution.** The field's mount focus runs once, so a
   *  switch would otherwise leave focus on the marker that was pressed;
   *  narrow keeps its panel effect above. A revision re-resolves the target
   *  without setting `focusComposerPending`, so this effect never focuses
   *  the textarea and focus stays wherever it was. */
  $effect(() => {
    const pending = focusComposerPending;
    const at = composingHtml;
    const node = composerEl;
    const wide = layoutWide;
    if (!pending || !wide || at === null || node === null) return;
    focusComposerPending = false;
    node.querySelector<HTMLTextAreaElement>('textarea')?.focus({ preventScroll: true });
  });

  /**
   * The drift is written back where it is drawn: a diff's overlay ages a
   * drifted code thread as it re-anchors it, and this viewer is the
   * overlay's counterpart for a document, so the review record reads what
   * the reader sees. A thread the landing MOVED is not drift - it still
   * sits at its line - so only a stale one ages. Resolved and
   * already-outdated comments are left alone. For HTML and SVG the server's
   * resolution is always null, so the client's own placement is the drift.
   */
  $effect(() => {
    if (!held.reviewable || held.path === null) return;
    if (htmlKind !== null && !htmlAdopted) return;
    for (const spot of placements) {
      if (!spot.stale) continue;
      const thread = spot.thread;
      if (draftIds.has(thread.id)) continue;
      // **A read with no landing is an older server, not drift.** Aging every
      // thread on one would write Outdated into the store for a document the
      // server never placed, so only a landing that is present ages.
      if (htmlKind === null && thread.resolution === null) continue;
      if (thread.status !== 'open' && thread.status !== 'addressed') continue;
      void connection
        ?.dispatch(statusCommand(slot, scope, thread.id, 'Outdated'))
        ?.catch((why: unknown) => {
          report('a comment could not be aged', why);
        });
    }
  });

  /**
   * The comment target a composer is open on: the rendered block, or the
   * block's own source line from its hover `+`. The line is the anchor;
   * `target` is what decides which lines the comment captures.
   */
  let composing = $state<{ row: number; line: number; target: 'block' | 'line' } | null>(null);
  /** The source line text the markdown/text composer was opened on, captured
   *  so a revision re-resolves the row it moved to. */
  let composingLineText = $state<string | null>(null);
  let commentText = $state('');
  /** The box whose take is running, stamped when the take starts: it is what
   *  says the take goes with that box and lands only there. */
  let takeIn = $state<number | 'feedback' | 'edit' | null>(null);
  /** The exact line and target the open block composer was on, kept with the
   *  take so words that land after the box closed reopen where the reader
   *  was - a line comment must not come back as a section comment. */
  let takeLine = $state<number | null>(null);
  let takeTarget = $state<'block' | 'line'>('block');
  /** The HTML target and captured anchor the open composer was on when the
   *  take started: a landing resolves the target through them rather than
   *  the ordinal stamped at take start, which a revision never updates. */
  let takeAt = $state.raw<HtmlTarget | null>(null);
  let takeAnchor = $state.raw<HtmlAnchor | null>(null);
  /** The source line text a markdown/text take began on, for the same reason. */
  let takeLineText = $state<string | null>(null);
  /** The route hand-off id the feedback take was spoken into, so neither its
   *  card nor its landed words ever reach another ask's box. */
  let takeAsk = $state<string | null>(null);
  /** The box the page's own take line is drawn in: the box the attempt was
   *  made in, so a failed take shows there and nowhere else. */
  let lineIn = $state<'composing' | 'feedback' | 'edit' | null>(null);
  /** The box the last attempt began in, stamped when the take starts so a
   *  late microphone failure still names its box after a reset cleared the
   *  take binding. */
  let startedIn = $state<'composing' | 'feedback' | 'edit' | null>(null);
  /** The box whose take placed the record's current landed notice: the
   *  notice's line (a truncated take's warning) draws only in that box while
   *  it is drawn, independent of the next take's binding. */
  let noticeIn = $state<'composing' | 'feedback' | 'edit' | null>(null);
  /** The identity of the notice `noticeIn` owns: the box draws this notice
   *  and no other, so a re-read cannot move a different notice into it. */
  let noticeFor = $state<string | null>(null);
  /** The identity of a record notice dismissed with its owner box, so a
   *  record that still carries it cannot fall through to another box. */
  let noticeCleared = $state<string | null>(null);
  /** Hand the record's notice to `box`: it owns this notice until another
   *  box's take places one or the box closes. */
  function ownNotice(box: 'composing' | 'feedback' | 'edit', notice: Notice): void {
    noticeIn = box;
    noticeFor = noticeIdentity(notice);
    noticeCleared = null;
  }
  /** Clear `box`'s (or any box's) ownership of the record's notice. A notice
   *  the closed box owned is marked dismissed so it cannot fall through to
   *  another box still drawing the same record. */
  function clearNotice(box?: 'composing' | 'feedback' | 'edit'): void {
    if (box !== undefined && box !== noticeIn) return;
    const notice = composer.notice;
    if (noticeIn !== null && notice !== null && noticeIdentity(notice) === noticeFor) {
      noticeCleared = noticeFor;
    }
    noticeIn = null;
    noticeFor = null;
  }
  /** Clear the composer's own dictation state: closing or moving the box
   *  takes its landed warning and any refused-press or failed-take line with
   *  it. */
  function clearComposerState(): void {
    clearNotice('composing');
    if (lineIn === 'composing') {
      dictateLine = null;
      lineIn = null;
    }
  }
  /** Whether the take being attempted began at the feedback box's mic. */
  let pressedFeedback = $state(false);
  /** Whether the take being attempted began at an EDIT box's mic. */
  let pressedEdit = $state(false);
  /** The one box: the answer's note, carried to the agent with whichever
   *  answer is chosen, and the review's own description when drafts exist. */
  let feedbackText = $state('');
  let feedbackField = $state<HTMLElement | null>(null);
  /** Whether send feedback was pressed with nothing written: the hint turns
   *  into the requirement until the box has words. */
  let feedbackHint = $state(false);

  /**
   * The box an EDIT opens, wherever a comment is drawn: the thread - or the
   * local draft - it changes, over the page's own take, so editing wears the
   * same mic, bar and panel as every other box here.
   */
  let edit = $state<ReplyBox & { draftId: string | null }>({
    thread: null,
    index: null,
    draftId: null,
    draft: '',
    busy: false,
    line: null,
    phase: null,
    silent: null,
    panel: false,
    take: null,
    wire: null,
  });
  let editField = $state<HTMLElement | null>(null);
  /** Whether the edit box is drawn: a filed turn or a local draft being edited. */
  const editBoxOpen = $derived(edit.thread !== null || edit.draftId !== null);

  /** The resolved comments the reader opened back up: collapsed by default,
   *  the same rule every surface keeps. */
  const opened = new SvelteSet<string>();

  /** Whether the current layout draws the edit box's editor: the flow rows or
   *  stale section of a markdown or text document, the wide margin track
   *  while it is open, or the narrow sheet's current cards. An HTML/SVG draft
   *  or thread that is not a placed card draws in the stale section. */
  function editBoxDrawn(): boolean {
    if (edit.draftId !== null) {
      const id = edit.draftId;
      if (!drafts.some((draft) => draft.id === id)) return false;
      if (htmlKind === null) return true;
      const card = htmlCards.find(
        (placedCard) => placedCard.kind === 'draft' && placedCard.placement.draft.id === id,
      );
      if (card === undefined) return true;
      if (layoutWide) return trackOpen;
      return (
        panelOpen &&
        panelCards.some(
          (panelCard) => panelCard.kind === 'draft' && panelCard.placement.draft.id === id,
        )
      );
    }
    if (edit.thread !== null) {
      const id = edit.thread;
      const openedHere = opened.has(id);
      if (held.state !== 'landed') return true;
      const thread = held.threads.find((candidate) => candidate.id === id);
      if (thread === undefined) return false;
      if (unplaceable.some((spot) => spot.thread.id === id)) return true;
      if (statusName(thread.status) === 'resolved' && !openedHere) return false;
      if (htmlKind === null) return true;
      const card = htmlCards.find(
        (placedCard) => placedCard.kind === 'thread' && placedCard.placement.thread.id === id,
      );
      if (card === undefined) return false;
      if (layoutWide) return trackOpen;
      return (
        panelOpen &&
        panelCards.some(
          (panelCard) => panelCard.kind === 'thread' && panelCard.placement.thread.id === id,
        )
      );
    }
    return false;
  }

  /** **An edit box whose editor is not drawn closes with it.** A filing clears
   *  the scope's drafts and a re-read can resolve or remove the edited thread,
   *  unmounting the box while its id stayed set; the narrow sheet refilters or
   *  closes, and the wide rail hides or the layout flips, unmounting the
   *  editor the edit state belongs to. Clear the state whenever the current
   *  container does not draw the item, and cancel any unsubmitted take the
   *  closed box held. A reading gap holds no threads, so the thread side waits
   *  for a landed read rather than closing the box and cancelling its take on
   *  an empty revision. */
  $effect(() => {
    void layoutWide;
    void trackOpen;
    void panelOpen;
    void panelCards;
    void htmlCards;
    void held;
    void drafts;
    void unplaceable;
    if (edit.draftId === null && edit.thread === null) return;
    if (editBoxDrawn()) return;
    if (edit.draftId !== null) {
      edit.draftId = null;
      edit.draft = '';
    }
    if (edit.thread !== null) {
      edit.thread = null;
      edit.index = null;
      edit.draft = '';
    }
    clearClosedEditState();
  });

  /**
   * The seat's own record, read as an observer: the take's phase and the
   * notice a landing arrives on are the record's, and this page reads one for
   * exactly that - the words a take leaves reach a page only through it.
   */
  let session = $state<SessionRead>({ wire: null, refused: null, review: false });
  $effect(() => {
    return watchSession(connection, slot, false).subscribe(($next) => {
      session = $next;
    });
  });
  const composer = $derived(composerFrom(session.wire?.composer));

  /** The parked document hand-off matching this route's id, read from the
   *  seat's pending asks; null on a deep link or once the ask leaves. */
  const parkedHandoff = $derived.by(() => {
    if (handoff === null) return null;
    for (const raw of session.wire?.pending_asks ?? []) {
      const ask = askFrom(raw);
      if (ask?.kind === 'document_hand_off' && ask.request.id === handoff) return ask.request;
    }
    return null;
  });

  /** The route's hand-off id last observed parked in the seat's pending
   *  asks. A refused read cannot prove that ask left, but only an ask seen
   *  parked before the refusal is the route's to hold. The held id clears
   *  whenever the route no longer names it, and on any readable read with no
   *  parked ask: a hold is only the route's own ask across a refusal, never
   *  a previous route's id to revive if the route names it again later. */
  let parkedAskId = $state<string | null>(null);
  $effect(() => {
    if (parkedHandoff !== null) {
      parkedAskId = parkedHandoff.id;
      return;
    }
    if (handoff !== parkedAskId) {
      parkedAskId = null;
      return;
    }
    if (session.wire !== null && session.refused === null) {
      parkedAskId = null;
    }
  });

  /** Whether the seat's read is refused while the route names a hand-off
   *  whose ask it was holding: the wire goes null and the pending asks cannot
   *  be read, so that ask is treated as still pending rather than gone. */
  const refusedHandoff = $derived(
    handoff !== null && session.refused !== null && parkedAskId === handoff,
  );

  /** Whether the route still holds the deck's state: the parked hand-off
   *  itself, or a refused seat read that cannot prove the ask left. */
  const deckHere = $derived(parkedHandoff !== null || refusedHandoff);

  /** The shell bar's title and path: the hand-off's kind title while parked,
   *  else the viewer's own name. */
  const shownPath = $derived(held.path ?? path);
  const fileName = $derived.by(() => {
    const segments = shownPath.split('/').filter((segment) => segment !== '');
    return segments.at(-1) ?? shownPath;
  });
  const barTitle = $derived(
    handoff !== null ? handoffTitle('document', fileName) : `document · ${fileName}`,
  );
  const barPath = $derived(shownPath);
  const kindName = $derived(
    typeof held.kind === 'string' ? held.kind : held.kind === null ? 'none' : 'other',
  );
  function backToChat(): void {
    goTo({ name: 'session', slot });
  }
  function onFeedbackMic(): void {
    pressedFeedback = true;
    pressedEdit = false;
  }

  /** The line a take this page could not start left behind, drawn in the
   *  block's own box - and the memory of a landed notice, which is what says
   *  whether a take's words are this page's to place at all. */
  let dictateLine = $state<TakeLine | null>(null);
  /** The page's own name: the take carries it and the memory reads it, one
   *  literal so the two ends cannot disagree. */
  const surface = 'doc' as const;
  const landing = new Landing(surface);

  /** The box's own field, so a landing, or a panel close, can put the
   *  keyboard back where the words are. */
  let field = $state<HTMLElement | null>(null);

  /**
   * The axes and input this seat dictates with, held as the composer's page
   * holds its own and written back to this machine's storage.
   */
  let axesEdit = $state<DictateAxes | null>(null);
  let deviceEdit = $state<string | null>(null);
  const key = $derived(boxKey(slot));
  const defaults = $derived(connection.settings()?.dictate ?? DEFAULT_AXES);
  const axes = $derived(axesEdit ?? axesFor(key, defaults));
  const device = $derived(deviceEdit ?? deviceFor(key));

  function setAxes(next: DictateAxes): void {
    axesEdit = next;
    rememberAxes(key, next);
  }

  function setDevice(next: string | null): void {
    deviceEdit = next;
    rememberDevice(key, next);
  }

  /**
   * The take this page owns: the same one the composer wears, addressed to
   * the seat this document belongs to, over the composer's own mic control.
   */
  const dictate = new Dictation({
    connection: () => connection,
    seat: () => slot,
    surface,
    shown: () => composer.take !== null,
    options: () => axesFor(boxKey(slot), defaults),
    device: () => deviceFor(boxKey(slot)),
    capture: openCapture,
    onStart: () => {
      // The take belongs to the box the press came from, which is the open
      // one: the mic is drawn only inside a box.
      takeIn = pressedEdit ? 'edit' : pressedFeedback ? 'feedback' : (composing?.row ?? null);
      takeAsk = takeIn === 'feedback' ? handoff : null;
      takeLine = composing?.line ?? null;
      lineIn = pressedEdit ? 'edit' : pressedFeedback ? 'feedback' : 'composing';
      startedIn = lineIn;
      takeTarget = composing?.target ?? 'block';
      takeAt = htmlKind !== null && composingHtml !== null ? composingHtml : null;
      takeAnchor = takeAt === null ? null : captureAnchor(takeAt, htmlTargets);
      takeLineText =
        htmlKind === null && takeLine !== null ? (lines[takeLine - 1]?.text ?? null) : null;
      dictateLine = null;
      // **A refused answer is not this take's line.** The deck's own line
      // belongs to the take the reader just began, so the stale refusal clears
      // with the take rather than masking its opening and failure lines.
      if (takeIn === 'feedback') {
        deckLine = null;
        if (finishState.kind === 'refused') finishState = { kind: 'idle' };
      }
      // The arm this take's landing waits on, set at the press, on the seat
      // the take belongs to, with the notice the record was already showing -
      // which the memory skips rather than spending the arm on.
      landing.arm(boxKey(slot), composer.notice);
    },
    // A capture the socket drops takes its arm with it: no notice will spend
    // it, and the stored proof is the reload path.
    onDropped: () => landing.drop(),
    onLine: (line) => {
      // The take's own line belongs to the box it began in, and no landing is
      // coming for it: the arm goes with the failure. A reset that already
      // cleared that box's binding owns nothing here, so the late failure is
      // dropped rather than stamped into whatever box is now on screen.
      const box = startedIn;
      const owns =
        box === 'feedback'
          ? takeIn === 'feedback'
          : box === 'edit'
            ? takeIn === 'edit' && editBoxOpen
            : box === 'composing'
              ? composerOwnsTake()
              : false;
      if (owns) {
        lineIn = box;
        dictateLine = line;
      }
      landing.drop();
    },
    onRefused: (line) => {
      // A refused press belongs to the box that was pressed.
      lineIn = pressedEdit ? 'edit' : pressedFeedback ? 'feedback' : 'composing';
      dictateLine = line;
    },
  });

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

  const rowPhase = $derived(takePhase(dictate, composer.take, slot));
  /** What the deck's take row is doing: only a take the deck itself began. */
  const deckPhase = $derived(takeIn === 'feedback' ? rowPhase : null);
  /** Whether the deck's own microphone open has outlasted the delay. */
  const feedbackOpening = $derived(takeIn === 'feedback' && openingShown);
  /** Whether a feedback take's microphone is still opening: its opening line
   *  owns the status slot, so a landed warning waits until the take is over
   *  or the opening line appears. */
  const feedbackOpeningPending = $derived(
    takeIn === 'feedback' && (dictate.opening || feedbackOpening),
  );
  /** Whether a feedback take owns the box: its card is drawn, or the
   *  microphone open is in flight or past its drawn delay. */
  const feedbackTakeOpen = $derived(
    takeIn === 'feedback' && (rowPhase !== null || feedbackOpening || dictate.opening),
  );
  const rowWire = $derived(takeCounts(dictate, slot));
  /** What the row says when the device is feeding this page's capture nothing. */
  const rowSilent = $derived(takeSilenceLine(dictate, slot)?.text ?? null);

  /** What dictation means to this page, in the shape the shared boxes read. */
  const voice: Voice = {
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
      return axes;
    },
    get device() {
      return device;
    },
    get defaults() {
      return defaults;
    },
    onaxes: setAxes,
    ondevice: setDevice,
    abandon: () => {
      landing.drop();
      dictate.act('cancel');
    },
  };

  /**
   * The thread cards' edit surface, over this page's one edit box: the
   * review page's `ThreadTurn` draws the act and the box per turn, and the
   * page keeps the state they share with the draft editor.
   */
  const turnEditor: TurnEditor = {
    box: edit,
    voice,
    begin: (thread, index, text) => {
      edit.thread = thread;
      edit.index = index;
      edit.draftId = null;
      edit.draft = text;
    },
    send: (thread, index, text) => {
      void editedThread(thread, index, text);
    },
    cancel: () => {
      edit.thread = null;
      edit.index = null;
      edit.draft = '';
      clearClosedEditState();
    },
    press: () => {
      pressedEdit = true;
      pressedFeedback = false;
    },
    hold: () => {
      pressedEdit = true;
      pressedFeedback = false;
    },
    field: (el: HTMLElement | null) => {
      editField = el;
      el?.focus();
    },
  };

  /** The clock the thread turns' age chips read against. */
  const now = Date.now();

  /** What the edit box reads off the page's state, the way every box does. */
  $effect(() => {
    edit.take = composer.take;
    edit.wire = rowWire;
    edit.phase = takeIn === 'edit' ? rowPhase : null;
    edit.panel = dictate.panel && pressedEdit;
    edit.line = editTakeLine;
  });

  /** Drop an unplaceable take's binding: the box is not reopened and no
   *  stale target or words are left for a later landing. */
  function forgetTake(): void {
    takeIn = null;
    takeLine = null;
    takeTarget = 'block';
    takeAt = null;
    takeAnchor = null;
    takeLineText = null;
    takeAsk = null;
  }

  /**
   * Whether a submitted take this page began is still on its way back: its
   * capture is draining, or a released take's landing has not arrived. An
   * open or recording take waits on nothing yet.
   */
  function takeToLand(): boolean {
    if (dictate.opening) return false;
    const live = dictate.take;
    if (live !== null) return live.submitted;
    return landing.armed;
  }

  /**
   * The edit box has closed: an edit take binding with no landing to wait for
   * goes with it (cancelling a live unsubmitted capture so it does not record
   * into a box nothing draws), and an edit failure line goes with the box. A
   * submitted take keeps its binding so its words still land in `edit.draft`
   * even though the box is closed.
   */
  function clearClosedEditState(): void {
    if (edit.thread !== null || edit.draftId !== null) return;
    if (takeIn === 'edit' && !takeToLand()) {
      const live = dictate.take;
      if (dictate.opening || (live !== null && !live.submitted)) {
        landing.drop();
        dictate.act('cancel');
      }
      forgetTake();
    }
    if (lineIn === 'edit') {
      dictateLine = null;
      lineIn = null;
    }
    clearNotice('edit');
  }

  /** **Composer state belongs to one document.** A route address change
   *  reuses this instance for another document, so every bit of composer and
   *  composer-take state captured on the old rows, blocks or sheet - its
   *  draft, its failed-take line and its feedback note - is dropped rather
   *  than re-homed onto the new document. The edit box and an edit take are
   *  cleared with it. While an ask is parked on this route the deck's
   *  feedback box belongs to the deck: its feedback take keeps its binding,
   *  its dictation settings panel stays where the reader put it, and its
   *  failed-take line stays with the deck. A refused seat read keeps a parked
   *  ask's deck state - binding, note, panel, line - until the seat's read
   *  lands again, since the asks cannot be read. Any bottom box that is not the parked
   *  deck's - a deep link's or an unparked hand-off route's - belongs to the
   *  document, as every composer or edit box does, and goes with it. The
   *  narrow sheet (`panelOpen` and its token) closes. */
  function resetDocumentState(): void {
    // Only the parked deck's feedback box is the deck's, including through a
    // refused seat read until the seat's read lands again; a deep link's bottom-box
    // feedback take, or one spoken into an ask this route does not hold
    // parked, belongs to the document it was spoken on.
    const deckFeedback =
      takeIn === 'feedback' && takeAsk !== null && takeAsk === handoff && deckHere;
    // A refused microphone press in the deck's box leaves its line stamped
    // there with no take bound; a document change while the deck stays parked
    // keeps that line with the box the reader is looking at.
    const deckLineHome = deckFeedback || (lineIn === 'feedback' && deckHere);
    const forgotTake = takeIn !== null && !deckFeedback;
    if (forgotTake) {
      const live = dictate.take;
      if (dictate.opening || (live !== null && !live.submitted)) {
        landing.drop();
        dictate.act('cancel');
      }
      forgetTake();
    }
    composing = null;
    composingLineText = null;
    composingHtml = null;
    composingAnchor = null;
    composerTrigger = null;
    commentText = '';
    selectedOrdinal = null;
    revealPending = false;
    focusComposerPending = false;
    composerFieldFocused = false;
    panelOpen = false;
    panelOrdinal = null;
    panelClosing = false;
    panelToken = null;
    setLiveDocPanelToken(null);
    cardHoverOrdinal = null;
    cardHoverKey = null;
    hoverOrdinal = null;
    edit.thread = null;
    edit.index = null;
    edit.draftId = null;
    edit.draft = '';
    pressedEdit = false;
    // The deck's settings panel stays with its box while the ask stays parked
    // (a refused seat read cannot prove it left); the deck's own feedback
    // take's or refused press's failed line stays with it, and a composer,
    // edit or bottom-box take's line goes with the document whose reset drops
    // it, whether or not the reset itself cancelled or forgot the take.
    if (!deckHere) {
      pressedFeedback = false;
      feedbackText = '';
      feedbackHint = false;
    }
    // The parked deck keeps its landed warning across a document change; a
    // composed or edit notice belongs to the document that reset drops it.
    if (!(deckHere && noticeIn === 'feedback')) clearNotice();
    if (!deckLineHome) {
      dictateLine = null;
      lineIn = null;
    }
    if (!pressedEdit && !pressedFeedback) dictate.panel = false;
  }

  /** The document address this instance is showing: the seat and the path.
   *  A re-hand changes only `handoff`, not the path or the seat, so the
   *  address is unchanged and this effect does not reset the state. */
  let docAddress: string | null = null;
  $effect(() => {
    const address = `${slot.org}\u0000${slot.project}\u0000${slot.label}\u0000${path}`;
    if (docAddress === null) {
      docAddress = address;
      return;
    }
    if (docAddress === address) return;
    docAddress = address;
    untrack(() => {
      resetDocumentState();
    });
  });

  function normalizedSource(text: string): string {
    return text.trim().replace(/\s+/g, ' ').toLowerCase();
  }

  /** The row in this version holding a markdown/text take's line. A row
   *  whose span carries the captured line's normalized text is preferred:
   *  the row covering the taken line first, else the carrying row nearest
   *  that line (lowest row on a tie); a line whose text no row carries falls
   *  back to the row covering the taken line. */
  function findTakeRow(takenLine: number, takenText: string | null): DocRow | null {
    const rowAt = rows.find((row) => takenLine >= row.line && takenLine <= row.end) ?? null;
    const wanted = takenText === null ? '' : normalizedSource(takenText);
    if (wanted === '') return rowAt;
    const carries = (row: DocRow): boolean =>
      lines.slice(row.line - 1, row.end).some((held) => normalizedSource(held.text) === wanted);
    if (rowAt !== null && carries(rowAt)) return rowAt;
    const carrying = rows.filter(carries);
    if (carrying.length === 0) return rowAt;
    const distance = (row: DocRow): number =>
      takenLine < row.line ? row.line - takenLine : takenLine > row.end ? takenLine - row.end : 0;
    return carrying.reduce((best, row) => {
      const gap = distance(row);
      const bestGap = distance(best);
      return gap < bestGap || (gap === bestGap && row.line < best.line) ? row : best;
    });
  }

  /**
   * A landed take puts its words at the end of the box that began it, once.
   *
   * **A box that is not open, or no longer the take's own, has nowhere to put
   * them** - the reader closed the composer or moved it - and the words are
   * dropped rather than written where the reader is not. A notice this page
   * never watched is refused by the memory and must not touch the open box.
   *
   * **A carried notice is the record re-handing words to a box this page no
   * longer holds** - the page that began the take is gone, so the spot, the
   * thread or the turn they came from cannot be named. They are dropped, the
   * same rule a closed box gets, rather than guessed into another box. A
   * notice that names no surface is an older server and keeps its old road
   * to the composer.
   */
  $effect(() => {
    // **A composer take needs the landed read to resolve its target; edit
    // and feedback takes place without one.** An unlanded read has no
    // document rows for the take and no HTML targets to resolve against (a
    // reading state draws only the pending line; a refusal draws its
    // sentence), and the derived `rows` for markdown/text is one raw fallback
    // row from `rowsOf('')` (line 1) that `findTakeRow` would match for a
    // line-1 take, so the notice waits for the landed read; `held.state` and
    // `takeIn` are read so the effect re-runs when either changes.
    const readState = held.state;
    const take = takeIn;
    if (readState !== 'landed' && take !== 'edit' && take !== 'feedback') return;
    // **Whether this page's own take produced the words**, read before
    // placing: the placement spends the arm, and the guard below is about a
    // record re-hand this page has no claim on (#3193 review).
    const notice = composer.notice;
    const armedHere = landing.armed;
    const words = landing.place(boxKey(slot), notice, composer.take?.generation ?? null);
    if (words === null) {
      // **A record line notice is the take's own end.** The landing memory
      // spends this take's arm on it and places no words, so the box that
      // began the take is the box that draws the line.
      if (armedHere && !landing.armed && notice !== null && notice.kind === 'line') {
        const box = ownedTakeBox();
        if (box !== null) ownNotice(box, notice);
      }
      return;
    }
    if (notice === null) return;
    if (
      !armedHere &&
      composer.take === null &&
      notice.kind === 'landed' &&
      notice.carried === true
    ) {
      return;
    }
    // Whose words these are is settled now, open box or not: the record hands
    // the same notice over on every write.
    landing.placed(notice);
    if (takeIn === null) return;
    if (takeIn === 'edit') {
      edit.draft = joined(edit.draft, words);
      editField?.focus();
      // **An open edit box keeps the binding through its landing**, so the
      // record's notice (a landed take's truncated warning) draws in the box
      // that received the words rather than falling to the feedback box; a
      // submitted take that landed after its box closed still put its words
      // in `edit.draft` and drops its binding so no stale edit box owns the
      // page's notices.
      if (editBoxOpen) {
        ownNotice('edit', notice);
        return;
      }
      forgetTake();
      if (lineIn === 'edit') {
        dictateLine = null;
        lineIn = null;
      }
      clearNotice();
      return;
    }
    if (takeIn === 'feedback') {
      const sameAsk = takeAsk === handoff;
      takeIn = null;
      takeAsk = null;
      // The words belong to the ask they were spoken into: once the route
      // moved on, the binding is dropped without filling the new box, and
      // the feedback box loses the owner it had.
      if (!sameAsk) {
        clearNotice('feedback');
        return;
      }
      ownNotice('feedback', notice);
      feedbackText = joined(feedbackText, words);
      feedbackField?.focus();
      // The landing is the take's end: nothing is left on its way back, so
      // the box's binding clears with it.
      return;
    }
    // The words were submitted: the box is settled on the target that began
    // the take, resolved against this revision rather than the ordinal
    // stamped at take start, where the reader sees them. HTML/SVG resolves by
    // the captured anchor (key, then scored quote, through the shared
    // resolver); markdown/text by the taken line's row and captured text. A
    // target the revision removed or left ambiguous drops the take's binding
    // with forgetTake and returns without appending the words. A composer
    // already on the resolved target is kept as it stands; a composer on
    // another target is replaced by the take's box.
    // **The branch follows the take's own kind, not the read's**: HTML/SVG
    // takes stamp their target at take start and markdown/text takes carry
    // none, so a take of the other kind finds no targets or rows in the
    // landed read and drops its binding.
    const at = takeAt;
    if (at !== null) {
      const found = resolveComposingTarget(at, takeAnchor, htmlTargets);
      if (found.kind !== 'matched') {
        clearNotice();
        forgetTake();
        return;
      }
      const onTake = composingHtml === found.target;
      if (!onTake) {
        const line = found.target.ordinal;
        composing = { row: line, line, target: 'block' };
        composingLineText = null;
        composingHtml = found.target;
        composingAnchor = captureAnchor(found.target, htmlTargets);
        selectedOrdinal = line;
        revealPending = true;
        focusComposerPending = true;
        // A composer displaced from another target loses its typed draft:
        // the box is the take's, and only its words belong in it.
        commentText = '';
        if (!layoutWide) {
          const opener = document.querySelector<HTMLElement>(
            `.doc-html-add[data-ordinal="${line}"]`,
          );
          openPanel(line, opener, false);
        }
      }
    } else {
      const row = findTakeRow(takeLine ?? takeIn, takeLineText);
      if (row === null) {
        clearNotice();
        forgetTake();
        return;
      }
      const onTake =
        composing?.row === row.line &&
        composing.line === row.line &&
        composing.target === takeTarget;
      if (!onTake) {
        const remounts = composing === null || composing.row !== row.line;
        composing = { row: row.line, line: row.line, target: takeTarget };
        composingLineText = lines[row.line - 1]?.text ?? null;
        // The reopened or replaced box takes the caret when its field mounts;
        // a same-row target switch keeps the mounted field, focused below.
        focusComposerPending = remounts;
        // A composer displaced from another row loses its typed draft: the
        // box is the take's, and only its words belong in it.
        commentText = '';
      }
    }
    commentText = joined(commentText, words);
    ownNotice('composing', notice);
    field?.focus();
  });

  /**
   * **A take goes with its box.** Closing the composer, or moving it to
   * another block or another line, ends the take rather than leaving the
   * microphone capturing into a box nothing draws - whose words would land
   * under another target, one press from being filed against the wrong part.
   */
  $effect(() => {
    if (takeIn === null || takeIn === 'feedback' || takeIn === 'edit') return;
    // The take's identity is the whole target, not just the row: the `+` is
    // live mid-take, and a press on another line is another box.
    const still =
      composing?.row === takeIn && composing.line === takeLine && composing.target === takeTarget;
    if (still) return;
    // A take already SUBMITTED is not this effect's to cancel: the server
    // would read the stop as an abandon and drop words the reader kept.
    const live = dictate.take;
    if (dictate.opening || (live !== null && !live.submitted)) {
      // The arm goes with the cancelled take: no notice is coming for it, and
      // a standing arm would ride the next one that does.
      landing.drop();
      dictate.act('cancel');
    }
    // A closed or moved box's own notice and line go with it, whatever
    // another box's take or arm says about a landing.
    clearComposerState();
    // A take with no landing still on its way back loses its binding with
    // its box: no stale composer take may hide notices from the boxes that
    // remain, and no closed-box words may reopen a box. A submitted take
    // keeps its binding so its landing can bring the box back with its words.
    if (!takeToLand()) {
      forgetTake();
    }
  });

  /** Whether a box that received the record's landed notice is drawn: the
   *  composer while it is open, the edit box while open, or either feedback
   *  box home. */
  function noticeDrawn(box: 'composing' | 'feedback' | 'edit'): boolean {
    if (box === 'composing') return composing !== null;
    if (box === 'edit') return editBoxOpen;
    return feedbackHome;
  }

  /** The box a running take draws the record's line in. */
  const activeNoticeBox = $derived<'composing' | 'feedback' | 'edit' | null>(
    takeIn === 'feedback'
      ? 'feedback'
      : takeIn === 'edit' && editBoxOpen
        ? 'edit'
        : composerOwnsTake()
          ? 'composing'
          : null,
  );

  /** The box whose own take is bound right now, or null when none is. A
   *  feedback take counts only for the ask it was spoken into. */
  function ownedTakeBox(): 'composing' | 'feedback' | 'edit' | null {
    if (takeIn === 'feedback' && takeAsk === handoff) return 'feedback';
    if (takeIn === 'edit' && editBoxOpen) return 'edit';
    if (composerOwnsTake()) return 'composing';
    return null;
  }

  /**
   * The box that owns the record's notice. A notice draws in the box whose
   * take placed it (`noticeIn`) and no other; a notice dismissed with its
   * box draws nowhere. Only a line notice never owned falls to the running
   * take's box; a landed notice never falls through to another box.
   */
  const noticeBox = $derived.by((): 'composing' | 'feedback' | 'edit' | null => {
    const notice = composer.notice;
    if (notice === null) return null;
    const identity = noticeIdentity(notice);
    if (noticeCleared === identity) return null;
    if (noticeIn !== null && noticeFor === identity) {
      return noticeDrawn(noticeIn) ? noticeIn : null;
    }
    if (notice.kind === 'line' && noticeIn === null) return activeNoticeBox;
    return null;
  });
  const noticeTakeLine = $derived(noticeLine(composer.notice, landing.holds(composer.notice)));

  /** Whether a box's own line is drawn on the page: the composer open, the
   *  edit box, or either feedback box home. A refused press stamps its line
   *  with no take bound, so the box that draws it is the one on screen rather
   *  than one owning a running take. */
  function lineDrawn(box: 'composing' | 'feedback' | 'edit'): boolean {
    if (box === 'composing') return composing !== null;
    if (box === 'edit') return editBoxOpen;
    return feedbackHome;
  }

  /** The line drawn in `box`. A non-null `dictateLine` belongs only to
   *  `lineIn`'s box, and hides every record notice line while that box is
   *  drawn; once its box is closed or the line is gone, the record's notice
   *  line shows only in the box that owns it. */
  function boxLine(box: 'composing' | 'feedback' | 'edit'): TakeLine | null {
    if (dictateLine !== null) {
      if (lineIn === box && lineDrawn(box)) return dictateLine;
      if (lineIn === null || lineDrawn(lineIn)) return null;
    }
    return noticeBox === box ? noticeTakeLine : null;
  }
  const composerLine = $derived(boxLine('composing'));
  const editTakeLine = $derived(boxLine('edit'));
  const feedbackLine = $derived(boxLine('feedback'));

  /**
   * The box a key-begun take belongs to: the one the reader's caret is in,
   * else the open block composer, else the feedback box - the one the exit
   * row draws.
   */
  function pttBox(): 'composing' | 'feedback' | 'edit' | null {
    const active = document.activeElement;
    if (active !== null && active !== document.body) {
      if (active === field) return 'composing';
      if (active === feedbackField) return 'feedback';
      if (active === editField) return 'edit';
    }
    if (edit.thread !== null || edit.draftId !== null) return 'edit';
    if (composing !== null) return 'composing';
    // A take already running keeps its box, so the key's release can end it -
    // a feedback binding only while its box is still drawn.
    if (takeIn !== null && (takeIn !== 'feedback' || feedbackBox)) {
      return takeIn === 'feedback' ? 'feedback' : takeIn === 'edit' ? 'edit' : 'composing';
    }
    if (feedbackBox) return 'feedback';
    return parkedHandoff !== null && finishState.kind !== 'done' ? 'feedback' : null;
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
      pressedFeedback = at === 'feedback';
      pressedEdit = at === 'edit';
      (at === 'feedback' ? feedbackField : at === 'edit' ? editField : field)?.focus();
    },
  });

  /** Whether the open composer is the box that began the running take. An
   *  HTML/SVG take goes with its captured target; a markdown/text take with
   *  the row its own line resolves to, never merely a matching ordinal. */
  function composerOwnsTake(): boolean {
    if (composing === null) return false;
    if (typeof takeIn !== 'number') return false;
    if (takeTarget !== composing.target) return false;
    if (composingHtml !== null) return takeAt === composingHtml;
    const row = findTakeRow(takeLine ?? takeIn, takeLineText);
    return row !== null && row.line === composing.row;
  }

  /**
   * Esc belongs to one thing at a time, top to bottom: the edit box's
   * settings panel, the open composer's own take, the composer's settings
   * panel, the narrow sheet (its composer first, then the sheet itself), a
   * live take on the seat, the feedback box's settings panel, then any
   * remaining composer (the wide floating HTML composer, or the in-flow
   * markdown and text box at either layout).
   */
  $effect(() => {
    const onDown = (event: KeyboardEvent): void => {
      if (event.key === 'Tab' && panelOpen) {
        if (panelEl === null) return;
        const focusable = [
          ...panelEl.querySelectorAll<HTMLElement>(
            'button, [href], input, select, textarea, [tabindex]:not([tabindex="-1"])',
          ),
        ].filter((element) => !element.hasAttribute('disabled'));
        const first = focusable[0];
        const last = focusable[focusable.length - 1];
        if (first === undefined || last === undefined) {
          event.preventDefault();
          panelEl.focus();
          return;
        }
        const at = document.activeElement;
        const outside = !(at instanceof Node) || !panelEl.contains(at);
        const atStart = outside || at === panelEl || at === first;
        const atEnd = outside || at === panelEl || at === last;
        if (event.shiftKey && atStart) {
          event.preventDefault();
          last.focus();
        } else if (!event.shiftKey && atEnd) {
          event.preventDefault();
          first.focus();
        }
        return;
      }
      if (event.key !== 'Escape') return;
      if (event.repeat) return;
      if (dictate.panel && pressedEdit) {
        event.preventDefault();
        event.stopPropagation();
        dictate.panel = false;
        pressedEdit = false;
        // The settings hang off the edit box, so its field gets the caret back.
        editField?.focus();
        return;
      }
      if (composerOwnsTake() && (dictate.take !== null || dictate.opening || dictate.held)) {
        event.preventDefault();
        event.stopPropagation();
        landing.drop();
        dictate.act('cancel');
        return;
      }
      if (dictate.panel && composing !== null && !pressedFeedback && !pressedEdit) {
        event.preventDefault();
        event.stopPropagation();
        dictate.panel = false;
        field?.focus();
        return;
      }
      if (panelOpen) {
        event.preventDefault();
        event.stopPropagation();
        if (composing !== null) closeComposer();
        else closePanel();
        return;
      }
      if (dictate.take !== null || dictate.opening || dictate.held) {
        event.preventDefault();
        event.stopPropagation();
        landing.drop();
        dictate.act('cancel');
        // The abandoned take has nothing landing, so its binding goes.
        if (takeIn === 'feedback') {
          takeIn = null;
          takeAsk = null;
        }
        return;
      }
      if (dictate.panel) {
        event.preventDefault();
        event.stopPropagation();
        dictate.panel = false;
        const wasFeedback = pressedFeedback;
        pressedFeedback = false;
        // The box the take's mic belongs to gets the caret back.
        const target = wasFeedback ? feedbackField : field;
        if (target !== null) target.focus();
        else focusAfterPanel();
        return;
      }
      if (composing !== null) {
        event.preventDefault();
        event.stopPropagation();
        closeComposer();
        return;
      }
    };
    window.addEventListener('keydown', onDown, true);
    return () => window.removeEventListener('keydown', onDown, true);
  });

  /** The door's one verb: approve or feedback where a call is parked, and
   *  plain done on a deep link, where there is nothing to answer. */
  type Finish = 'approve' | 'feedback' | 'done';
  let finishState = $state<
    | { kind: 'idle' }
    | { kind: 'sending'; answer: Finish }
    | { kind: 'done'; answer: Finish; number: number | null }
    | { kind: 'refused'; answer: Finish; why: string }
  >({ kind: 'idle' });
  /** The review this round filed, kept across a refused answer so a retry
   *  still names it. */
  let filedReview = $state<{ reviewId: string | null; number: number | null } | null>(null);

  /** The answer press that has not yet left the page: approve or send
   *  feedback through the crossing and its confirmation beat, or not now
   *  through its pre-navigation beat. The answer commands are fire-and-forget,
   *  so their dispatch resolves before the server's refusal frame arrives;
   *  this is what keeps the page listening for that frame after the write.
   *  Cleared on refusal, or once the beat ends or the press fails. */
  let pendingAnswer = $state<'approve' | 'feedback' | 'not_now' | null>(null);

  /** How long a fire-and-forget answer stays watched for a refusal frame
   *  after its write resolved: the answer's confirmation beat, and the
   *  not-now beat before the page leaves. */
  const ANSWER_BEAT_MS = 1200;

  /** The confirmation beat that will leave the viewer, if one is running. */
  let beatTimer: ReturnType<typeof setTimeout> | null = null;

  /** A new press, a refusal, or the page leaving calls off the beat it supersedes. */
  function cancelBeat(): void {
    if (beatTimer === null) return;
    clearTimeout(beatTimer);
    beatTimer = null;
  }

  /** A refusal or landing line the deck carries in its own slot. */
  let deckLine = $state<HandoffLine | null>(null);

  /** Whether the deck is drawn: a parked ask, before any finish lands. */
  const deckShown = $derived(parkedHandoff !== null && finishState.kind !== 'done');

  /** Whether the feedback box is drawn: any drafts waiting in this document's
   *  scope once the read stopped loading - a refused read's held drafts
   *  included, since the filing needs only the stored threads. */
  const feedbackBox = $derived(held.state !== 'reading' && drafts.length > 0);
  /** Whether either feedback box is on screen - the deck, or the deep-link
   *  box - or a refused seat read still holds the deck's box state. */
  const feedbackHome = $derived(deckShown || feedbackBox || refusedHandoff);

  /** The finish sentence the bottom slot draws after an answer or a done. */
  const finishLine = $derived.by(() => {
    if (finishState.kind !== 'done') return '';
    const verb =
      finishState.answer === 'approve'
        ? 'approved'
        : finishState.answer === 'feedback'
          ? 'sent back'
          : 'done';
    const review = finishState.number === null ? '' : ` - review left (R${finishState.number})`;
    const tail = handoff === null ? '.' : ' - the agent has it.';
    return `${verb}${review}${tail}`;
  });

  /** The deck's requirement, in words: approve may carry the box empty,
   *  send feedback may not. */
  const handoffHint = $derived(
    feedbackHint && feedbackText.trim() === ''
      ? 'write what is off before sending feedback'
      : 'approve may carry this empty; send feedback needs words',
  );

  /** Narrow a take's line into the shared deck's vocabulary. */
  function handoffLine(line: { tone: string; text: string } | null): HandoffLine | null {
    if (line === null) return null;
    const tone =
      line.tone === 'bad' ||
      line.tone === 'warn' ||
      line.tone === 'ok' ||
      line.tone === 'accent' ||
      line.tone === 'muted'
        ? line.tone
        : 'muted';
    return { tone, text: line.text };
  }

  /** What the deck's status line says: a not-now refusal, the answer's
   *  refusal, or the deck's own take's line. While the deck's microphone is
   *  opening the opening line owns the slot, so a landed warning waits. */
  const deckStatusLine = $derived.by((): HandoffLine | null => {
    if (feedbackOpeningPending) return null;
    if (deckLine !== null) return deckLine;
    if (pendingAnswer === 'not_now') return { tone: 'muted', text: 'sending...' };
    if (finishState.kind === 'refused') return { tone: 'bad', text: finishState.why };
    return handoffLine(feedbackLine);
  });

  /** What the deep-link box's status line says, narrowed through the deck's
   *  own tone vocabulary so both boxes draw the same classes. */
  const feedbackStatusLine = $derived(handoffLine(feedbackLine));

  /** A new parked ask starts with an empty note and no carried line. */
  let lastParkedId: string | null = null;
  /** Bumped with every reset, so an answer continuation still crossing from
   *  the ask it was pressed for can tell the deck has moved on. */
  let askGeneration = 0;
  /** The exact note Not now already sent as a prompt for this ask: a retry
   *  skips the prompt while the field still carries those words, and sends
   *  edited words afresh. */
  let promptedWords: string | null = null;

  /**
   * A feedback take goes with the box it was spoken into. An unsubmitted
   * capture left running after the ask changes or the deck leaves would
   * record into a box nothing draws; a take already submitted is left to
   * land.
   */
  function cancelFeedbackTake(): void {
    if (takeIn !== 'feedback') return;
    const live = dictate.take;
    if (dictate.opening || (live !== null && !live.submitted)) {
      landing.drop();
      dictate.act('cancel');
    }
  }

  /**
   * Whether the feedback take is a submitted one still on its way back: its
   * words are coming to the box, so its binding must outlive the ask reset.
   * Anything else leaves nothing to wait for.
   */
  function feedbackTakeToLand(): boolean {
    if (takeIn !== 'feedback' || dictate.opening) return false;
    const live = dictate.take;
    return live !== null && live.submitted;
  }

  /** The feedback box's own take ends, and its panel closes, when
   *  `feedbackHome` turns false - the box is no longer home. A refused seat
   *  read for a parked ask holds it home while the box is undrawn. */
  $effect(() => {
    if (!feedbackHome) return;
    return () => {
      // A feedback box's own failure line goes with the box; a composer's or
      // an edit box's line stays with its own.
      const feedbackTake = takeIn === 'feedback' || lineIn === 'feedback';
      cancelFeedbackTake();
      // A cancelled take leaves nothing to land, so its binding goes with the
      // box; a submitted take keeps it for the landing that clears it.
      if (takeIn === 'feedback' && !feedbackTakeToLand()) takeIn = null;
      if (feedbackTake) {
        dictateLine = null;
        lineIn = null;
      }
      clearNotice('feedback');
      if (pressedFeedback) {
        pressedFeedback = false;
        dictate.panel = false;
        // The panel went with the box; a keyboard that was in either must not
        // fall to the page body.
        if (document.activeElement === null || document.activeElement === document.body) {
          focusAfterPanel();
        }
      }
    };
  });

  /** The deck's open settings panel keeps the keyboard when a refused seat
   *  read unmounted the deck and the seat's read lands again: the remounted
   *  deck puts focus inside the panel, or its note field, rather than leaving
   *  it on the page body. */
  $effect(() => {
    if (!deckShown || !pressedFeedback || !dictate.panel) return;
    const active = document.activeElement;
    if (active !== null && active !== document.body) return;
    const control = document.querySelector<HTMLElement>(
      '.hf-ask .pop button, .hf-ask .pop input, .hf-ask .pop select, .hf-ask .pop textarea, .hf-ask .pop a[href]',
    );
    if (control !== null) {
      control.focus({ preventScroll: true });
      return;
    }
    feedbackField?.focus({ preventScroll: true });
  });

  /** Whether the seat's pending asks still hold the document hand-off `id`.
   *  A refused seat read sets the wire null, so the asks cannot be read and
   *  the ask is treated as still pending rather than gone: a route or parked
   *  change must never forget a review it cannot prove left. Read untracked so
   *  a pending-asks change never re-runs an ask-tracking effect. */
  function docAskPending(id: string): boolean {
    const asks = untrack(() => {
      if (session.wire === null || session.refused !== null) return null;
      return session.wire.pending_asks;
    });
    if (asks === null) return true;
    for (const raw of asks) {
      const ask = askFrom(raw);
      if (ask?.kind === 'document_hand_off' && ask.request.id === id) return true;
    }
    return false;
  }

  /** The route's hand-off id is the ask every press belongs to: another id
   *  (null included) moves the ask even before its call is parked, so an
   *  answer continuation or beat still crossing for the old one drops. A
   *  left route forgets the review filed under its hand-off id once that ask
   *  is no longer parked; one still in the seat's pending asks keeps it. */
  let lastRouteHandoff: string | null = null;
  $effect(() => {
    const id = handoff;
    askGeneration += 1;
    cancelBeat();
    if (id === lastRouteHandoff) return;
    const previous = lastRouteHandoff;
    lastRouteHandoff = id;
    if (previous !== null && !docAskPending(previous)) forgetFiledReview(previous);
  });

  $effect(() => {
    // A refused seat read cannot prove the route's ask left, so the id stays
    // the route's hand-off until the seat's read lands again.
    const id = parkedHandoff?.id ?? (refusedHandoff ? handoff : null);
    if (id === lastParkedId) return;
    const previous = lastParkedId;
    lastParkedId = id;
    if (id === null) {
      if (previous !== null) {
        // A feedback take's or refused press's line goes with its deck; a
        // composer's or an edit box's line is not the deck's to clear.
        const deckTake = takeIn === 'feedback' || lineIn === 'feedback';
        cancelFeedbackTake();
        // Only the deck's own take goes: a submitted feedback take keeps its
        // binding so its words reach the box, and a row or edit take is not
        // the deck's to clear. The deep link's box is the same ask context
        // only while the route still names the ask the take was spoken into;
        // a take from another route is dropped with its binding.
        if (takeIn === 'feedback' && (!feedbackTakeToLand() || takeAsk !== handoff)) {
          takeIn = null;
          takeAsk = null;
        }
        if (deckTake) {
          dictateLine = null;
          lineIn = null;
        }
        const deckPanel = pressedFeedback && dictate.panel;
        pressedFeedback = false;
        // A comment or edit panel is not the deck's to close.
        if (deckPanel) dictate.panel = false;
        deckLine = null;
        clearNotice('feedback');
        // A refused seat read is not the ask leaving, and an ask the seat
        // still lists is not gone either: its filed review stays on record.
        if (session.refused === null && !docAskPending(previous)) forgetFiledReview(previous);
      }
      return;
    }
    askGeneration += 1;
    cancelBeat();
    // A feedback take's or refused press's line goes with its ask; a
    // composer's or an edit box's line is not the deck's to clear.
    const deckTake = takeIn === 'feedback' || lineIn === 'feedback';
    cancelFeedbackTake();
    // A submitted feedback take outlives the reset only for the ask it was
    // spoken into; another ask's take is dropped with its binding rather
    // than drawn or landed in the new box.
    if (takeIn === 'feedback' && (takeAsk !== id || !feedbackTakeToLand())) {
      takeIn = null;
      takeAsk = null;
    }
    feedbackText = '';
    feedbackHint = false;
    deckLine = null;
    clearNotice('feedback');
    finishState = { kind: 'idle' };
    pendingAnswer = null;
    filedReview = null;
    promptedWords = null;
    if (deckTake) {
      dictateLine = null;
      lineIn = null;
    }
    const deckPanel = pressedFeedback && dictate.panel;
    pressedFeedback = false;
    if (deckPanel) dictate.panel = false;
  });

  /**
   * **A refused answer is drawn where the answers are.** The answer command
   * is fire-and-forget, so the socket's own error frame - tagged with the
   * operation - is what says a call no longer waiting refused the press; a
   * page that read only the dispatch's promise would leave as though the
   * answer had landed.
   */
  $effect(() => {
    const seat = subjectKey({ session: slot });
    return connection.onMessage((message: ServerMessage) => {
      if (message.kind !== 'error' || message.what !== 'respond_document_hand_off') return;
      if (
        message.seat !== null &&
        message.seat !== undefined &&
        subjectKey({ session: message.seat }) !== seat
      )
        return;
      if (pendingAnswer === null) return;
      if (pendingAnswer === 'not_now') {
        cancelBeat();
        pendingAnswer = null;
        deckLine = { tone: 'bad', text: message.why };
        return;
      }
      // The confirmation beat after the write resolved still belongs to the
      // answer: the refusal can land after the dispatch's promise settled.
      if (finishState.kind !== 'sending' && finishState.kind !== 'done') return;
      if (finishState.answer === 'done') return;
      cancelBeat();
      pendingAnswer = null;
      finishState = { kind: 'refused', answer: finishState.answer, why: message.why };
    });
  });

  /** Whether this page has been destroyed, which a pending return checks
   *  before it moves the app out from under whatever the reader is on. */
  let left = false;
  $effect(() => {
    return () => {
      left = true;
      cancelBeat();
    };
  });

  /** Open the composer on a rendered block, or on its own source line. A
   *  press on the block is the whole-section comment; a press on its `+` is
   *  a comment at that exact line. */
  function openComposer(row: DocRow, line: number, target: 'block' | 'line'): void {
    clearComposerState();
    const same =
      composing?.row === row.line && composing.line === line && composing.target === target;
    const remounts = composing === null || composing.row !== row.line;
    composing = same ? null : { row: row.line, line, target };
    composingLineText = same ? null : (lines[line - 1]?.text ?? null);
    composingHtml = null;
    composingAnchor = null;
    composerTrigger = null;
    commentText = '';
    // A deliberate open takes the caret when the field mounts; a same-row
    // switch keeps the mounted Field (unless a take card replaces it), so a
    // mounted field is focused directly below and nothing stays pending for a
    // later row move. Toggling the box closed leaves nothing pending.
    focusComposerPending = !same && (remounts || field === null);
    composerFieldFocused = false;
    // The panel was opened off the box that is going; it goes with it.
    dictate.panel = false;
    if (!same && !remounts) field?.focus();
  }

  /** Close the composer, whatever target it was on. Cancel is a close, not a
   *  press on the block: a line comment must not reopen as a section one. */
  function closeComposer(): void {
    const at = composingHtml;
    composing = null;
    composingLineText = null;
    composingHtml = null;
    composingAnchor = null;
    focusComposerPending = false;
    composerFieldFocused = false;
    commentText = '';
    dictate.panel = false;
    selectedOrdinal = null;
    revealPending = false;
    // A failed composer take's line goes with its closed box even while a
    // submitted take is still on its way back to bring the box reopen.
    clearComposerState();
    const trigger = composerTrigger;
    composerTrigger = null;
    let returned = false;
    if (trigger !== null && trigger.isConnected) {
      trigger.focus();
      returned = document.activeElement === trigger;
    }
    if (!returned && at !== null) {
      const marker = document.querySelector<HTMLElement>(
        `.doc-html-add[data-ordinal="${at.ordinal}"]`,
      );
      marker?.focus();
    }
    // The restored focus is a return, not a hover: closing clears the band.
    hoverOrdinal = null;
  }

  /** The comment target nearest an event inside the shadow root, by identity. */
  function targetOfEvent(event: Event): HtmlTarget | null {
    const targets = htmlTargets;
    if (targets.length === 0) return null;
    for (const node of event.composedPath()) {
      if (!(node instanceof Element)) continue;
      const found = targets.find((target) => target.element === node);
      if (found !== undefined) return found;
    }
    return null;
  }

  /** Read whether the layout is wide (the margin track) or narrow (the inline
   *  layer and panel), and whether this call flipped it wide (the narrow panel
   *  goes with it). */
  function readLayoutWide(observed?: number): boolean {
    if (observed !== undefined && observed > 0) layoutContentWidth = observed;
    let width = layoutContentWidth;
    if (width === null || width <= 0) {
      const element = bodyEl;
      const client = element?.clientWidth ?? 0;
      if (element !== null && client > 0) {
        // clientWidth is the padding box; the @container query reads the
        // content box, so subtract the paddings and borders.
        const style = typeof getComputedStyle === 'function' ? getComputedStyle(element) : null;
        const size = (value: string | undefined): number => {
          const parsed = Number.parseFloat(value ?? '');
          return Number.isFinite(parsed) ? parsed : 0;
        };
        const padding = size(style?.paddingLeft) + size(style?.paddingRight);
        const border = size(style?.borderLeftWidth) + size(style?.borderRightWidth);
        width = Math.max(0, client - padding - border);
      }
    }
    if (width === null || width <= 0) width = typeof window === 'undefined' ? 0 : window.innerWidth;
    const wide = width >= 1100;
    const flippedWide = wide && !lastLayoutWide;
    lastLayoutWide = wide;
    layoutWide = wide;
    return flippedWide;
  }

  let measureQueued = false;

  /** Re-measure the overlay and the wide blocks, once a frame at most. */
  function queueMeasure(): void {
    if (measureQueued) return;
    measureQueued = true;
    const run = (): void => {
      measureQueued = false;
      measureAll();
    };
    if (typeof requestAnimationFrame === 'function') requestAnimationFrame(run);
    else run();
  }

  /** Stable identity for a wide-block door, so a re-measure keeps the DOM
   *  node attached to its element when the block list shifts. */
  let nextWideId = 1;
  const wideIds = new WeakMap<Element, number>();
  function wideId(element: Element): number {
    const existing = wideIds.get(element);
    if (existing !== undefined) return existing;
    const id = nextWideId;
    nextWideId += 1;
    wideIds.set(element, id);
    return id;
  }

  /** Whether a target sits inside a closed details (its summary is still
   *  rendered and stays visible). */
  function hiddenByClosedDetails(element: Element): boolean {
    for (let parent = element.parentElement; parent !== null; parent = parent.parentElement) {
      if (parent.localName !== 'details' || parent.hasAttribute('open')) continue;
      const summary = Array.from(parent.children).find((child) => child.localName === 'summary');
      if (summary !== undefined && summary.contains(element)) continue;
      return true;
    }
    return false;
  }

  /** Open every closed details ancestor hiding the target; answers whether
   *  the content changed. A summary target is always rendered, so only
   *  content under a closed fold opens it. */
  function openClosedDetails(element: Element): boolean {
    let opened = false;
    for (let parent = element.parentElement; parent !== null; parent = parent.parentElement) {
      if (parent.localName !== 'details' || parent.hasAttribute('open')) continue;
      const summary = Array.from(parent.children).find((child) => child.localName === 'summary');
      if (summary !== undefined && summary.contains(element)) continue;
      parent.setAttribute('open', '');
      opened = true;
    }
    return opened;
  }

  /** Whether the browser has laid the document out at all (jsdom reports
   *  every box as zero-sized). */
  function layoutAvailable(): boolean {
    const base = bodyEl?.getBoundingClientRect();
    return base !== undefined && (base.width > 0 || base.height > 0);
  }

  /** Whether a target draws an overlay button: rendered, not beneath a
   *  closed details, and not a zero-rect phantom. */
  function targetRendered(element: Element): boolean {
    if (hiddenByClosedDetails(element)) return false;
    if (!layoutAvailable()) return true;
    const rect = element.getBoundingClientRect();
    if (rect.width > 0 || rect.height > 0) return true;
    return typeof element.getClientRects === 'function' && element.getClientRects().length > 0;
  }

  /** Measure a selection range in viewport coordinates. jsdom reports no
   *  boxes, so an absent or empty rect falls through to the origin. */
  function selectionRect(range: Range): { top: number; left: number } {
    if (typeof range.getBoundingClientRect === 'function') {
      const rect = range.getBoundingClientRect();
      if (rect.width > 0 || rect.height > 0 || rect.top !== 0 || rect.left !== 0) {
        return { top: rect.top, left: rect.left };
      }
    }
    if (typeof range.getClientRects === 'function') {
      const first = range.getClientRects()[0];
      if (first !== undefined) return { top: first.top, left: first.left };
    }
    return { top: 0, left: 0 };
  }

  /** Read the browser selection inside the shadow root and raise the pill
   *  when it starts inside a rendered target. */
  function readSelection(): void {
    const root = htmlShadow;
    const base = bodyEl;
    if (root === null || base === null || held.reviewable !== true) {
      selection = null;
      return;
    }
    const sel = window.getSelection();
    if (sel === null || sel.isCollapsed || sel.rangeCount === 0) {
      selection = null;
      return;
    }
    const range = sel.getRangeAt(0);
    if (!root.contains(range.startContainer)) {
      selection = null;
      return;
    }
    const target = targetForNode(htmlTargets, range.startContainer);
    if (target === null || !renderedOrdinals.includes(target.ordinal)) {
      selection = null;
      return;
    }
    const rect = selectionRect(range);
    const origin = base.getBoundingClientRect();
    selection = {
      ordinal: target.ordinal,
      top: rect.top - origin.top,
      left: rect.left - origin.left,
      text: sel.toString(),
    };
  }

  /** Press the selection pill: open the composer anchored on its target. */
  function pressPill(trigger: HTMLElement): void {
    const at = selection;
    selection = null;
    if (at === null) return;
    const target = htmlTargets.find((candidate) => candidate.ordinal === at.ordinal) ?? null;
    if (target !== null) openHtmlComposer(target, trigger);
  }

  /** The card wrapper's node and height, keyed by card key. */
  function trackCard(
    node: HTMLElement,
    key: string,
  ): { update(next: string): void; destroy(): void } {
    cardEls.set(key, node);
    let heldKey = key;
    return {
      update(next: string): void {
        if (cardEls.get(heldKey) === node) cardEls.delete(heldKey);
        heldKey = next;
        cardEls.set(heldKey, node);
      },
      destroy(): void {
        if (cardEls.get(heldKey) === node) cardEls.delete(heldKey);
      },
    };
  }

  /** Measure where each HTML rail card sits and the floating composer's box
   *  in the document body's coordinates. */
  function measureCardLayout(targets: readonly HtmlTarget[]): void {
    const byOrdinal = new SvelteMap<number, HtmlTarget>();
    for (const target of targets) byOrdinal.set(target.ordinal, target);
    const live = new Set(htmlCards.map((card) => card.key));
    for (const key of [...cardHeights.keys()]) {
      if (!live.has(key)) cardHeights.delete(key);
    }
    const heights = new SvelteMap<string, number>();
    for (const card of htmlCards) {
      const node = cardEls.get(card.key);
      if (node !== undefined) {
        const height = node.offsetHeight;
        cardHeights.set(card.key, height);
        heights.set(card.key, height);
      } else {
        heights.set(card.key, cardHeights.get(card.key) ?? 0);
      }
    }
    const main = mainEl;
    const track = trackEl;
    const nextTops = new SvelteMap<string, number>();
    if (layoutWide) {
      if (track !== null && htmlCards.length > 0) {
        const originTop = track.getBoundingClientRect().top;
        const items = htmlCards.map((card, index) => {
          const target = byOrdinal.get(card.ordinal);
          const anchorTop =
            target === undefined ? 0 : target.element.getBoundingClientRect().top - originTop;
          return { ordinal: index, anchorTop, height: heights.get(card.key) ?? 0 };
        });
        const tops = trackTops(items, 12);
        htmlCards.forEach((card, index) => {
          nextTops.set(card.key, tops.get(index) ?? 0);
        });
      }
    }
    noteTops = nextTops;
    const composeHeight = composerEl?.offsetHeight ?? 0;
    const at = composingHtml;
    if (layoutWide && at !== null && main !== null && bodyEl !== null) {
      const mainBox = main.getBoundingClientRect();
      const bodyBox = bodyEl.getBoundingClientRect();
      const style = getComputedStyle(main);
      const padLeft = Number.parseFloat(style.paddingLeft) || 0;
      const padRight = Number.parseFloat(style.paddingRight) || 0;
      const hidden = !targetRendered(at.element);
      let top = Math.max(0, bodyEl.offsetHeight - composeHeight - 8);
      if (!hidden) top = at.element.getBoundingClientRect().bottom - bodyBox.top + 8;
      const limit = Math.max(0, bodyEl.offsetHeight - composeHeight - 8);
      composerBox = {
        top: Math.max(0, Math.min(top, limit)),
        left: mainBox.left - bodyBox.left + padLeft,
        right: bodyBox.right - (mainBox.right - padRight),
      };
    } else {
      composerBox = null;
    }
  }

  /**
   * Measure every target and wide block relative to the document body: the
   * overlay buttons sit in the body's coordinates, and only a block that
   * outgrows its column earns the sideways door. Targets that do not draw
   * stay in the list for placement and the track, but earn no overlay.
   */
  function measureAll(targets: readonly HtmlTarget[] = htmlTargets): void {
    const shown: number[] = [];
    for (const target of targets) {
      if (targetRendered(target.element)) shown.push(target.ordinal);
    }
    renderedOrdinals = shown;
    measureCardLayout(targets);
    const base = bodyEl?.getBoundingClientRect();
    const originTop = base?.top ?? 0;
    const originLeft = base?.left ?? 0;
    const rects: Record<number, HtmlRect> = {};
    for (const target of targets) {
      if (!shown.includes(target.ordinal)) continue;
      const rect = target.element.getBoundingClientRect();
      rects[target.ordinal] = {
        top: rect.top - originTop,
        left: rect.left - originLeft,
        width: rect.width,
        height: rect.height,
      };
    }
    overlayRects = rects;
    const root = htmlShadow;
    if (root === null) {
      wideBlocks = [];
      return;
    }
    const blocks: HtmlWideBlock[] = [];
    for (const element of wideBlockCandidates(root)) {
      const wide = element.scrollWidth > element.clientWidth + 1;
      if (wide) element.setAttribute('data-forge-wide', '');
      else element.removeAttribute('data-forge-wide');
      if (!wide) continue;
      const owner = targets.find((target) => target.element === element);
      const rect = element.getBoundingClientRect();
      blocks.push({
        id: wideId(element),
        element,
        label: owner?.label ?? element.localName,
        top: rect.top - originTop,
        left: rect.left - originLeft,
      });
    }
    wideBlocks = blocks;
  }

  /** Open the HTML composer on a target, capturing its anchor at open time
   *  and remembering the control the reader pressed for cancel's focus. At
   *  narrow the sheet owns it: the composer draws at the sheet's top and the
   *  opening press's focusable opener is the marker when the block itself
   *  was pressed. */
  function openHtmlComposer(target: HtmlTarget, trigger: Element | null = null): void {
    const same = composing?.row === target.ordinal && composingHtml?.ordinal === target.ordinal;
    if (same) {
      closeComposer();
      return;
    }
    clearComposerState();
    selection = null;
    selectedOrdinal = target.ordinal;
    composing = { row: target.ordinal, line: target.ordinal, target: 'block' };
    composingLineText = null;
    composingHtml = target;
    composingAnchor = captureAnchor(target, htmlTargets);
    commentText = '';
    dictate.panel = false;
    revealPending = true;
    focusComposerPending = true;
    if (layoutWide) {
      composerTrigger = trigger instanceof HTMLElement ? trigger : null;
      return;
    }
    const opener =
      trigger instanceof HTMLElement && trigger !== target.element
        ? trigger
        : document.querySelector<HTMLElement>(`.doc-html-add[data-ordinal="${target.ordinal}"]`);
    composerTrigger = opener;
    openPanel(target.ordinal, opener, false);
  }

  /** Whether the keyboard is in the block composer that a submit is about to
   *  unmount, so the box's close hands it back rather than dropping it to the
   *  page body. */
  function keyboardInComposer(): boolean {
    const active = document.activeElement;
    if (active === null || active === document.body || active === field) return true;
    return active instanceof Element && active.closest('.doc-compose') !== null;
  }

  /** Write one HTML comment: a draft carrying its captured hybrid anchor. */
  function writeHtmlComment(): void {
    const written = commentText.trim();
    const at = composingHtml;
    const html = composingAnchor;
    if (written === '' || held.path === null || at === null || html === null) return;
    const hadKeyboard = keyboardInComposer();
    const draft: DocDraft = {
      id: mintPromptId(),
      line: at.ordinal,
      text: written,
      context: [html.quote],
      html,
    };
    addDraft(scope, draft);
    draftsVersion += 1;
    try {
      void connection
        ?.dispatch(upsertCommand(slot, scope, docThread(draft, held.path), written))
        ?.catch((why: unknown) => {
          report('a comment could not be stored', why);
        });
    } catch (why) {
      report('a comment could not be sent', why);
    }
    composing = null;
    composingLineText = null;
    composingHtml = null;
    composingAnchor = null;
    commentText = '';
    clearComposerState();
    // Only the composer's own settings panel went with the box; an edit box's
    // panel is still its box's.
    if (!pressedEdit && !pressedFeedback) dictate.panel = false;
    composerTrigger = null;
    selectedOrdinal = null;
    revealPending = false;
    focusComposerPending = false;
    composerBox = null;
    if (panelOpen) {
      panelEl?.focus();
    } else if (hadKeyboard) {
      focusAfterPanel();
    }
  }

  /** **The overlay markers start past the target's right edge**, so a tall
   *  target - a scaled SVG text box, for one - never lies under the `+` door.
   *  The body's right padding reserves the gutter the markers sit in, so
   *  they stay inside the body and unclipped. */
  const MARKER_GAP = 4;
  function markerLeft(rect: HtmlRect): string {
    return `${rect.left + rect.width + MARKER_GAP}px`;
  }

  /** Highlight a target's card and bring the target into view, opening any
   *  closed details hiding it first and scrolling once the reveal lands. A
   *  sheet card press closes the sheet first; the mark follows the selected
   *  ordinal. */
  function selectOrdinal(ordinal: number): void {
    if (!layoutWide && panelOpen) closePanel();
    selectedOrdinal = ordinal;
    const target = htmlTargets.find((candidate) => candidate.ordinal === ordinal);
    if (target === undefined) return;
    const revealed = openClosedDetails(target.element);
    if (revealed) queueMeasure();
    const scroll = (): void => {
      if (typeof target.element.scrollIntoView === 'function') {
        target.element.scrollIntoView({ block: 'nearest' });
      }
    };
    if (revealed) queueMicrotask(scroll);
    else scroll();
  }

  /** Whether a press on a card landed on one of its inner controls. */
  function cardControl(event: Event): boolean {
    const target = event.target;
    return (
      target instanceof Element &&
      target !== event.currentTarget &&
      target.closest('button, a, input, textarea, select') !== null
    );
  }

  /** Enter or Space on the card itself highlights its target; inner controls
   *  answer their own keys. */
  function cardKeydown(event: KeyboardEvent, ordinal: number): void {
    if (event.target !== event.currentTarget) return;
    if (event.key !== 'Enter' && event.key !== ' ') return;
    event.preventDefault();
    selectOrdinal(ordinal);
  }

  /** The bar's comment count: wide toggles the track, narrow opens the panel. */
  function pressCommentCount(trigger: HTMLElement | null): void {
    if (layoutWide) {
      trackOpen = !trackOpen;
      return;
    }
    if (panelOpen) {
      closePanel();
      return;
    }
    openPanel(null, trigger);
  }

  /** The current history entry as a plain record, so a push preserves it. */
  function historyState(): Record<string, unknown> {
    const current: unknown = history.state;
    return current !== null && typeof current === 'object'
      ? { ...(current as Record<string, unknown>) }
      : {};
  }

  /** Whether this history entry is the panel's own. */
  function historyHoldsPanel(): boolean {
    return isOwnDocPanelState(history.state, panelToken);
  }

  /** Open the narrow panel, taking one history entry so Back closes it. The
   *  card reveal scroll is skipped when the sheet opens for a composer, so
   *  the composer at its top is not scrolled out. */
  function openPanel(ordinal: number | null, trigger: HTMLElement | null, revealCard = true): void {
    const wasOpen = panelOpen;
    panelOpener =
      trigger ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    if (!panelOpen) {
      const token = mintDocPanelToken();
      history.pushState(
        {
          ...withoutPromptState(historyState()),
          [DOC_PANEL_STATE]: true,
          [DOC_PANEL_TOKEN]: token,
        },
        '',
        location.href,
      );
      panelToken = token;
      setLiveDocPanelToken(token);
      panelClosing = false;
    }
    panelOpen = true;
    panelOrdinal = ordinal;
    // A composer opens at the sheet's top: a sheet already scrolled down to
    // its cards resets before the composer focus effect runs, so the field
    // is not focused off screen.
    if ((wasOpen || !revealCard) && panelEl !== null) panelEl.scrollTop = 0;
    if (ordinal !== null) {
      selectedOrdinal = ordinal;
      if (revealCard && typeof requestAnimationFrame === 'function') {
        requestAnimationFrame(() => {
          const card = document.querySelector<HTMLElement>(
            `.doc-html-panel [data-ordinal="${ordinal}"]`,
          );
          if (card !== null && typeof card.scrollIntoView === 'function') {
            card.scrollIntoView({ block: 'nearest' });
          }
        });
      }
    }
  }

  /** Where focus goes when the panel closes and its opener is gone: the bar's
   *  comment count while comments remain, else the focusable shell. */
  function focusAfterPanel(): void {
    const control = document.querySelector<HTMLElement>('.doc-shell .hf-bar button.hf-btn.sm');
    if (control !== null) {
      control.focus();
      return;
    }
    const sheet = document.querySelector<HTMLElement>('.doc-page');
    if (sheet !== null) {
      if (!sheet.hasAttribute('tabindex')) sheet.setAttribute('tabindex', '-1');
      sheet.focus();
    }
  }

  /** The close itself: no history, just the state and the keyboard. An open
   *  sheet composer goes with the sheet, without focusing the composer's own
   *  trigger (the panel's opener handles the return). */
  function dropPanel(): void {
    focusComposerPending = false;
    composerFieldFocused = false;
    if (composing !== null) {
      composing = null;
      composingLineText = null;
      composingHtml = null;
      composingAnchor = null;
      commentText = '';
      composerTrigger = null;
      dictate.panel = false;
      selectedOrdinal = null;
      revealPending = false;
      clearComposerState();
    }
    const wasOpen = panelOpen;
    cardHoverOrdinal = null;
    cardHoverKey = null;
    panelOpen = false;
    panelOrdinal = null;
    setLiveDocPanelToken(null);
    panelToken = null;
    const opener = panelOpener;
    panelOpener = null;
    if (!wasOpen) return;
    if (opener !== null && opener.isConnected) {
      opener.focus();
    } else {
      focusAfterPanel();
    }
    // The restored focus is a return, not a hover: closing clears the band.
    hoverOrdinal = null;
  }

  /** Close the panel and step back over its history entry, when it has one. */
  function closePanel(): void {
    const holds = historyHoldsPanel();
    dropPanel();
    if (holds) {
      panelClosing = true;
      history.back();
    }
  }

  /** The sideways door: this block alone scrolls, the sheet stays vertical. */
  function scrollSideways(element: Element): void {
    const styled = element as Element & { style?: CSSStyleDeclaration };
    if (styled.style !== undefined) styled.style.overflowX = 'auto';
  }

  /** Write one comment: held as a draft here, upserted to the store the
   *  moment it is written - the answer is what files it into a review. */
  function writeComment(row: DocRow): void {
    const written = commentText.trim();
    const at = composing;
    if (written === '' || held.path === null || at === null) return;
    const hadKeyboard = keyboardInComposer();
    const draft: DocDraft = {
      id: mintPromptId(),
      line: at.line,
      text: written,
      context: at.target === 'block' ? row.context : lineContext(lines, at.line),
    };
    addDraft(scope, draft);
    draftsVersion += 1;
    try {
      void connection
        ?.dispatch(upsertCommand(slot, scope, docThread(draft, held.path), written))
        ?.catch((why: unknown) => {
          report('a comment could not be stored', why);
        });
    } catch (why) {
      report('a comment could not be sent', why);
    }
    composing = null;
    composingLineText = null;
    composingHtml = null;
    composingAnchor = null;
    focusComposerPending = false;
    composerFieldFocused = false;
    commentText = '';
    clearComposerState();
    // Only the composer's own settings panel went with the box; an edit box's
    // panel is still its box's.
    if (!pressedEdit && !pressedFeedback) dictate.panel = false;
    if (hadKeyboard) {
      focusAfterPanel();
    }
  }

  /** The page's refusal line for the edit and delete writes. */
  let said = $state<string | null>(null);

  /**
   * One write off the reader's own press, with the refusal drawn where the
   * press was: the edit and the delete answer through their reply, and a
   * `false` body is the store saying it did not take.
   */
  async function put(command: unknown): Promise<boolean> {
    const answer = connection.dispatch(command as never, slot);
    try {
      const body = await answer;
      said = null;
      if (body !== false) reread();
      return body !== false;
    } catch (why) {
      said = reasonOf(why);
      return false;
    }
  }

  /**
   * The document's own re-read: a write here rides the read the way a review
   * change rides the record on the other pages - without it the card keeps
   * the words the write replaced (measured live, the maintainer 2026-10-17, the edit
   * landing in the store and the page still reading the old text).
   */
  function reread(): void {
    connection.readDocument(slot, held.path ?? path, reviewable);
  }

  /** Replace one filed turn's words - the same upsert, identity kept. */
  async function editedThread(threadId: string, index: number, text: string): Promise<boolean> {
    const full = held.threads.find((thread) => thread.id === threadId);
    if (full === undefined) return false;
    const ok = await put(upsertCommand(slot, scope, withEditedTurn(full, index, text), text));
    if (!ok) return false;
    edit.thread = null;
    edit.index = null;
    edit.draft = '';
    clearClosedEditState();
    return true;
  }

  /** Replace one local draft's words, its stored thread carried along. */
  function editedDraft(draftId: string, text: string): void {
    const next = editDraftText(scope, draftId, text);
    if (next === null) return;
    draftsVersion += 1;
    if (held.path !== null && held.contentHash !== null) {
      void connection
        ?.dispatch(upsertCommand(slot, scope, docThread(next, held.path), text))
        ?.catch((why: unknown) => {
          report('an edited comment could not be stored', why);
        });
      reread();
    }
    edit.draftId = null;
    edit.draft = '';
    clearClosedEditState();
  }

  /** The retraction of a filed thread, wherever its card is drawn. */
  async function deletedThread(threadId: string): Promise<void> {
    if (!(await put(deleteCommand(slot, scope, threadId)))) return;
    if (edit.thread !== threadId) return;
    edit.thread = null;
    edit.index = null;
    edit.draft = '';
    clearClosedEditState();
  }

  /** Open a resolved comment back up: the status write every surface's
   *  reopen rides. */
  async function reopenedThread(threadId: string): Promise<void> {
    await put(statusCommand(slot, scope, threadId, 'Open'));
  }

  /** Resolve one comment: the reader's act, never the agent's reply. */
  async function resolvedThread(threadId: string): Promise<void> {
    if (!(await put(statusCommand(slot, scope, threadId, 'Resolved')))) return;
    if (edit.thread !== threadId) return;
    edit.thread = null;
    edit.index = null;
    edit.draft = '';
    clearClosedEditState();
  }

  /** The retraction of a local draft: off the shelf, and out of the store. */
  function deletedDraft(draftId: string): void {
    // The edited draft leaving closes its box with it, so no stale edit
    // binding stands over an unmounted editor.
    if (edit.draftId === draftId) {
      edit.draftId = null;
      edit.draft = '';
      clearClosedEditState();
    }
    clearDrafts(scope, [draftId]);
    draftsVersion += 1;
    void connection?.dispatch(deleteCommand(slot, scope, draftId))?.catch((why: unknown) => {
      report('a deleted comment could not be removed from the store', why);
    });
    reread();
  }

  /** Send the open edit box: a filed thread's turn, or a local draft. */
  function sendEdit(text: string): void {
    if (edit.thread !== null) void editedThread(edit.thread, edit.index ?? 0, text);
    else if (edit.draftId !== null) editedDraft(edit.draftId, text);
  }

  /** Whether a press started for `askId` under `turn` has lost its ask: a
   *  new one parked and reset the deck, or the route handed the viewer
   *  another. */
  function askMoved(turn: number, askId: string | null): boolean {
    return turn !== askGeneration || askId !== handoff;
  }

  /**
   * File the drafts as one review, through the same command a code review
   * rides. A refusal keeps the drafts and says why, and `null` means the
   * answer is not to be sent - nothing is answered until the review landed.
   */
  async function fileDrafts(answer: Finish): Promise<{
    reviewId: string | null;
    number: number | null;
  } | null> {
    const turn = askGeneration;
    const askId = handoff;
    const turnScope = scope;
    const pressSlot = slot;
    // **A review already filed by a refused answer is still this round's.**
    // The drafts went with the filing, so a retry has nothing to submit; it
    // must answer with the review the first press filed rather than telling
    // the agent a review exists and handing it no id. A remounted viewer reads
    // the module map the filing recorded it in.
    const known = filedReview ?? (askId === null ? null : filedReviewFor(askId));
    if (drafts.length === 0 && known !== null) return known;
    if (drafts.length === 0) {
      return { reviewId: known?.reviewId ?? null, number: known?.number ?? null };
    }
    // **A draft already on the wire is not this round's to file again.** When
    // every draft left in the scope belongs to another round's held filing,
    // the answer names the review this ask already knows rather than joining
    // that foreign round (and its review or refusal).
    if (known !== null && uncoveredDrafts(turnScope, drafts).length === 0) return known;
    const summary = feedbackText.trim();
    return fileDocumentDrafts(
      connection,
      pressSlot,
      turnScope,
      drafts,
      summary === '' ? null : summary,
    ).then((filed) => {
      if (!filed.ok) {
        if (!askMoved(turn, askId)) {
          finishState = { kind: 'refused', answer, why: filed.why };
        }
        return null;
      }
      draftsVersion += 1;
      // The filing landed whatever the page did next, so the review is
      // remembered under the ask even when this press's ask has moved on.
      if (askId !== null) noteFiledReview(askId, filed.review);
      if (askMoved(turn, askId)) return null;
      filedReview = filed.review;
      return filed.review;
    });
  }

  /**
   * Answer the parked hand-off: **approve** or **send feedback**, each with
   * the feedback box's words and the review the document's filing produced -
   * the viewer's Approve or send feedback, or the dock card's Approve with
   * unsent comments. Done is not one of them - a reader who presses neither
   * leaves the call parked, and the agent learns nothing it could read as
   * approval.
   *
   * **Send feedback needs words**, and the button says so rather than
   * disabling: a native disabled button leaves the tab order and explains
   * nothing, so an empty press draws the requirement beside the box and
   * sends nothing.
   */
  async function answer(outcome: 'approve' | 'feedback'): Promise<void> {
    if (pendingAnswer !== null || feedbackTakeOpen) return;
    if (outcome === 'feedback' && feedbackText.trim() === '') {
      feedbackHint = true;
      feedbackField?.focus();
      return;
    }
    const turn = askGeneration;
    const askId = handoff;
    feedbackHint = false;
    deckLine = null;
    cancelBeat();
    pendingAnswer = outcome;
    finishState = { kind: 'sending', answer: outcome };
    const filed = await fileDrafts(outcome);
    if (askMoved(turn, askId)) return;
    if (filed === null) {
      pendingAnswer = null;
      return;
    }
    if (askId !== null) {
      const note = feedbackText.trim();
      try {
        await connection.dispatch(
          {
            answer_document_hand_off: {
              key: slot,
              id: askId,
              answer: {
                [outcome]: {
                  review_id: filed.reviewId,
                  note: note === '' ? null : note,
                },
              },
            },
          },
          slot,
        );
      } catch (why) {
        if (askMoved(turn, askId)) return;
        pendingAnswer = null;
        finishState = { kind: 'refused', answer: outcome, why: reasonOf(why) };
        return;
      }
      // The error frame can land before the dispatch's promise resolves: a
      // refusal drawn while it was in flight is the page's answer, not a
      // confirmation the return path overwrites.
      if (askMoved(turn, askId)) return;
      if (answerRefused()) {
        pendingAnswer = null;
        return;
      }
    }
    returnTo(outcome, filed.number, ANSWER_BEAT_MS);
  }

  /** Decline the parked hand-off: the note's words still reach the session
   *  as a prompt under the answer, so nothing typed is dropped. */
  async function notNow(text: string): Promise<void> {
    if (handoff === null || pendingAnswer !== null) return;
    const turn = askGeneration;
    const askId = handoff;
    cancelBeat();
    finishState = { kind: 'idle' };
    pendingAnswer = 'not_now';
    deckLine = null;
    const words = text.trim();
    try {
      if (words !== '' && promptedWords !== words) {
        const uuid = mintPromptId();
        echoes.remember(boxKey(slot), uuid);
        await connection.dispatch(
          {
            prompt_under: {
              key: slot,
              text: words,
              attachments: [],
              uuid,
              source: 'you',
            },
          },
          slot,
        );
        if (askMoved(turn, askId)) return;
        // The words crossed with the prompt, so a retry after a refused
        // answer does not send them a second time.
        promptedWords = words;
      }
      await connection.dispatch(
        { answer_document_hand_off: { key: slot, id: askId, answer: 'not_now' } },
        slot,
      );
    } catch {
      if (askMoved(turn, askId)) return;
      pendingAnswer = null;
      deckLine = REFUSED_ANSWER;
      return;
    }
    if (askMoved(turn, askId)) return;
    // A refusal frame that landed while the write was crossing is the page's
    // answer: the listener has cleared the pending press and drawn its line.
    if (pendingAnswer !== 'not_now') return;
    returnNotNow(turn, askId);
  }

  /** Leave for the session after the Not now beat, unless a refusal landed
   *  inside it (the listener clears `pendingAnswer` and draws its line) or a
   *  new ask took the deck. */
  function returnNotNow(turn: number, askId: string | null): void {
    cancelBeat();
    beatTimer = setTimeout(() => {
      beatTimer = null;
      if (left) return;
      if (askMoved(turn, askId)) return;
      if (pendingAnswer !== 'not_now') return;
      pendingAnswer = null;
      goTo({ name: 'session', slot });
    }, ANSWER_BEAT_MS);
  }

  /**
   * File and leave without answering: the one verb a deep link has.
   *
   * **The door opens even when the document never did.** A refused read
   * whose scope holds no drafts has nothing to file - but the reader is
   * still owed the way back; one that holds drafts files them under the
   * route's scope like any other round.
   */
  async function done(): Promise<void> {
    if (finishState.kind === 'sending' || feedbackTakeOpen) return;
    const turn = askGeneration;
    const askId = handoff;
    cancelBeat();
    finishState = { kind: 'sending', answer: 'done' };
    const filed = await fileDrafts('done');
    if (askMoved(turn, askId)) return;
    if (filed === null) return;
    returnTo('done', filed.number, ANSWER_BEAT_MS);
  }

  /** Whether the socket refused the answer while it was in flight. A
   *  function because the listener writes the state from outside this
   *  function, which the compiler's flow narrowing cannot see. */
  function answerRefused(): boolean {
    return finishState.kind === 'refused';
  }

  /** Leave the viewer for the session it came from, drawing the one-line
   *  confirmation first when `after` gives it a beat to be read. */
  function returnTo(outcome: Finish, number: number | null, after: number): void {
    finishState = { kind: 'done', answer: outcome, number };
    cancelBeat();
    beatTimer = setTimeout(() => {
      beatTimer = null;
      if (left) return;
      // A refusal that arrived during the beat overrides the confirmation:
      // the page stays and draws it rather than leaving as though the call
      // had landed.
      if (answerRefused()) return;
      pendingAnswer = null;
      // The answer landed with the beat: a later round files its own review,
      // while a refusal inside the beat still keeps this one's id for a retry.
      filedReview = null;
      goTo({ name: 'session', slot });
    }, after);
  }

  /** The threads a row is the home of: their placed line is inside it. */
  function threadsUnder(row: DocRow): DocThreadPlacement[] {
    return placed.filter(
      (held) => held.line !== null && held.line >= row.line && held.line <= row.end,
    );
  }

  /** Whether a row holds a draft's line: the one condition the row's own
   *  draw and the store echo's suppression share. */
  function holdsDraft(row: DocRow, draft: DocDraft): boolean {
    return draft.line >= row.line && draft.line <= row.end;
  }

  /**
   * A kind the viewer does not draw, said as itself: the extension it
   * carries, or that it carries none.
   */
  function otherLine(kind: DocumentKind | null): string {
    if (kind !== null && typeof kind === 'object') {
      return kind.other === ''
        ? 'This document has no extension, and the viewer draws HTML, SVG, markdown, PDFs and text.'
        : `This is a .${kind.other} document; the viewer draws HTML, SVG, markdown, PDFs and text.`;
    }
    return 'The document is not a kind this viewer draws.';
  }
</script>

{#snippet controls()}
  {#if htmlKind !== null && held.reviewable && htmlCommentCount > 0}
    <!-- **A count with no placeable card is a statement, not a toggle.** The
         track and the panel only draw cards; an unplaced comment still
         counts, and pressing a toggle that shows nothing would claim a
         state with no surface behind it. -->
    {#if htmlCards.length > 0}
      <button
        class="hf-btn sm"
        type="button"
        aria-pressed={layoutWide ? trackOpen : panelOpen}
        onclick={(event) => pressCommentCount(event.currentTarget)}
        onkeydown={(event) => {
          // A held Enter or Space is one press, not a toggle storm: the native
          // button activates on keydown, so preventing the repeat's default
          // stops the repeated click.
          if (event.repeat && (event.key === 'Enter' || event.key === ' ')) event.preventDefault();
        }}>{htmlCommentCount} {htmlCommentCount === 1 ? 'comment' : 'comments'}</button
      >
    {:else}
      <span class="hf-btn sm"
        >{htmlCommentCount} {htmlCommentCount === 1 ? 'comment' : 'comments'}</span
      >
    {/if}
  {/if}
{/snippet}

{#snippet feedbackPanel()}
  {#if dictate.panel && pressedFeedback}
    <DictationPanel
      {connection}
      {axes}
      {defaults}
      bind={composer.bind}
      mode={composer.mode}
      {device}
      onaxes={setAxes}
      ondevice={setDevice}
      onclose={() => {
        dictate.panel = false;
        pressedFeedback = false;
        feedbackField?.focus();
      }}
    />
  {/if}
{/snippet}

{#snippet draftEditor()}
  <WordsBox
    class="doc-note doc-editbox"
    rows={2}
    placeholder="the comment's words..."
    label="edit this comment"
    sendLabel="save"
    box={edit}
    {voice}
    onsend={sendEdit}
    oncancel={() => {
      edit.draftId = null;
      edit.draft = '';
      clearClosedEditState();
    }}
    onpress={() => {
      pressedEdit = true;
      pressedFeedback = false;
    }}
    onhold={() => {
      pressedEdit = true;
      pressedFeedback = false;
    }}
    field={(el: HTMLElement | null) => {
      editField = el;
      el?.focus();
    }}
  />
{/snippet}

<!-- **One composer snippet for both HTML/SVG targets and markdown/text
     blocks**: the box, its take bar, the comment and cancel acts, the mic
     and its panel are shared; only the place it draws under and what its
     submit does differ. -->
{#snippet docComposer(submit: () => void, label: string, overlay = false)}
  <div class="doc-compose">
    <div class="line" class:takeline={rowPhase !== null}>
      {#if rowPhase !== null}
        <TakeCard
          take={composer.take}
          wire={rowWire}
          phase={rowPhase}
          oncancel={() => {
            landing.drop();
            dictate.act('cancel');
          }}
          spread
          silent={rowSilent}
        />
      {:else}
        <Field
          editor="nowhere"
          placeholder="comment on this part..."
          aria={{ label }}
          bind:value={commentText}
          onkeydown={(event: KeyboardEvent) => {
            // **Enter comments**, as the button does, with the button's
            // own guard: the same key sends in every box (the maintainer,
            // 2026-10-15).
            if (event.key !== 'Enter' || event.shiftKey) return;
            event.preventDefault();
            if (commentText.trim() !== '') submit();
          }}
          field={(el: HTMLElement | null) => {
            field = el;
            if (el === null) return;
            // Clicking the target opens a box that is already ready to
            // type: the reader types and presses Enter (the maintainer,
            // 2026-11-05). **The wide overlay composer is positioned by the
            // measure pass after this mount**, so the browser's own
            // scroll-to-focus would jump the canvas to the element's stale
            // top 0; its one nearest reveal scroll runs once it is placed
            // instead. At the narrow sheet top the box is already in view:
            // preventScroll keeps the sheet's own scroll position and no
            // reveal scroll runs. The in-flow markdown/text field takes the
            // caret only when a pending request asks for it - a deliberate
            // open or a landing's reopen - or when the reader's caret was in
            // the field before a remount (a row move, or a reading gap or
            // refusal), so a revision's remount does not steal focus from
            // outside.
            if (overlay) el.focus({ preventScroll: true });
            else if (focusComposerPending || composerFieldFocused) {
              focusComposerPending = false;
              el.focus();
            }
          }}
        />
      {/if}
    </div>
    <div class="doc-compose-acts">
      <button class="doc-comment-btn" disabled={commentText.trim() === ''} onclick={() => submit()}
        >comment</button
      >
      <button class="doc-cancel-btn" onclick={closeComposer}>cancel</button>
      {#if dictation}
        <DictateControl
          {dictate}
          onpress={() => {
            pressedFeedback = false;
            pressedEdit = false;
          }}
          onhold={() => {
            pressedFeedback = false;
            pressedEdit = false;
          }}
        />
      {/if}
    </div>
    {#if composerLine !== null}
      <div class="doc-dictateline {composerLine.tone}">{composerLine.text}</div>
    {/if}
    {#if dictate.panel && !pressedFeedback && !pressedEdit}
      <DictationPanel
        {connection}
        {axes}
        {defaults}
        bind={composer.bind}
        mode={composer.mode}
        {device}
        onaxes={setAxes}
        ondevice={setDevice}
        onclose={() => {
          dictate.panel = false;
          // The keyboard goes back where Escape puts it, so closing by the
          // button is not a dead end for a keyboard reader.
          field?.focus();
        }}
      />
    {/if}
  </div>
{/snippet}

{#snippet htmlCard(card: HtmlCard)}
  {#if card.kind === 'thread'}
    {@const spot = card.placement}
    {@const thread = spot.thread}
    {#if statusName(thread.status) === 'resolved' && !opened.has(thread.id)}
      <div
        class="doc-html-resolved"
        class:is-active={markOrdinal === card.ordinal}
        class:doc-html-card-hidden={!renderedOrdinals.includes(card.ordinal)}
        data-ordinal={card.ordinal}
        data-key={card.key}
      >
        <ResolvedMarker
          first={thread.comments[0]?.text ?? ''}
          where={targetLabel(card.ordinal)}
          onopen={() => {
            opened.add(thread.id);
            queueMeasure();
          }}
        />
      </div>
    {:else}
      <!-- The card carries its acts as buttons; its own press highlights the
           target, and Enter/Space on the card does the same for the keyboard. -->
      <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
      <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
      <div
        class="doc-note doc-html-card"
        class:doc-outdated={spot.stale}
        class:is-active={markOrdinal === card.ordinal}
        class:doc-html-card-hidden={!renderedOrdinals.includes(card.ordinal)}
        role="group"
        tabindex="0"
        aria-label={cardLabel(card.ordinal)}
        data-key={card.key}
        data-ordinal={card.ordinal}
        onclick={(event) => {
          if (cardControl(event)) return;
          selectOrdinal(card.ordinal);
        }}
        onkeydown={(event) => cardKeydown(event, card.ordinal)}
      >
        <div class="doc-notehead">
          {#if spot.movedFrom !== null}
            <span class="doc-movedfrom">moved from {spot.movedFrom}</span>
          {/if}
          {#if spot.stale}
            <span class="doc-cc">outdated</span>
          {/if}
          <!-- svelte-ignore a11y_click_events_have_key_events -->
          <!-- svelte-ignore a11y_no_static_element_interactions -->
          <div class="rv-acts" onclick={(event) => event.stopPropagation()}>
            {#if statusName(thread.status) === 'resolved'}
              <button class="rv-a" type="button" onclick={() => void reopenedThread(thread.id)}
                >reopen</button
              >
              <button
                class="rv-a"
                type="button"
                onclick={() => {
                  opened.delete(thread.id);
                  queueMeasure();
                }}>collapse</button
              >
            {:else}
              <button class="rv-a" type="button" onclick={() => void resolvedThread(thread.id)}
                >resolve</button
              >
            {/if}
            <ThreadDelete ondelete={() => void deletedThread(thread.id)} />
          </div>
        </div>
        {#each thread.comments as turn, index (index)}
          <ThreadTurn
            {turn}
            rounds={held.reviews}
            {index}
            {now}
            thread={thread.id}
            editor={turnEditor}
          />
        {/each}
      </div>
    {/if}
  {:else if card.kind === 'draft'}
    {@const draft = card.placement.draft}
    <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
    <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
    <div
      class="doc-note doc-draft doc-html-card"
      class:is-active={markOrdinal === card.ordinal}
      class:doc-html-card-hidden={!renderedOrdinals.includes(card.ordinal)}
      role="group"
      tabindex="0"
      aria-label={cardLabel(card.ordinal)}
      data-key={card.key}
      data-ordinal={card.ordinal}
      onclick={(event) => {
        if (cardControl(event)) return;
        selectOrdinal(card.ordinal);
      }}
      onkeydown={(event) => cardKeydown(event, card.ordinal)}
    >
      {#if card.placement.movedFrom !== null}
        <span class="doc-movedfrom">moved from {card.placement.movedFrom}</span>
      {/if}
      <span class="doc-who">you</span>
      <span class="doc-where">{targetLabel(card.ordinal)}</span>
      <Prose text={draft.text} preserveLines />
      <span class="doc-cc">drafted</span>
      <!-- svelte-ignore a11y_click_events_have_key_events -->
      <!-- svelte-ignore a11y_no_static_element_interactions -->
      <div class="rv-acts" onclick={(event) => event.stopPropagation()}>
        <button
          class="rv-a"
          type="button"
          onclick={() => {
            edit.draftId = draft.id;
            edit.thread = null;
            edit.index = null;
            edit.draft = draft.text;
          }}>edit</button
        >
        <ThreadDelete ondelete={() => deletedDraft(draft.id)} />
      </div>
    </div>
    {#if edit.draftId === draft.id}
      {@render draftEditor()}
    {/if}
  {/if}
{/snippet}

<main class="doc-shell doc-page" class:wide={held.kind === 'pdf'} data-kind={kindName}>
  <HandoffBar kind="document" title={barTitle} subtitle={barPath} onback={backToChat} {controls} />
  <div
    class="doc-canvas"
    onscroll={() => {
      selection = null;
    }}
  >
    {#if held.state === 'reading'}
      <p class="pending">Opening {path}...</p>
    {:else if held.state === 'refused'}
      <p class="doc-said">{held.refused}</p>
    {:else if held.bytes !== null && held.bytes.length === 0}
      <p class="doc-empty">The document is empty.</p>
      <!-- A read that says not reviewable draws read-only: the wire's own shape,
         and what a server from before the read answered the document's own
         reviewability answers a cold markdown or text open with. -->
    {:else if held.kind === 'markdown' && !held.reviewable}
      <article class="doc-body"><Prose {text} /></article>
    {:else if held.kind === 'text' && !held.reviewable}
      <article class="doc-body"><pre class="doc-text">{text}</pre></article>
    {:else if held.kind === 'pdf'}
      <article class="doc-body"><Pdf bytes={held.bytes ?? new Uint8Array()} /></article>
    {:else if held.kind === 'html' || held.kind === 'svg'}
      {#if htmlResult !== null}
        {#if htmlResult.refused !== null}
          <p class="doc-said">{htmlResult.refused}</p>
        {:else if !held.reviewable}
          <article class="doc-body doc-html-body">
            <div class="doc-html-main">
              {#if htmlResult.stripped}
                <p class="doc-html-notice">
                  viewed as a static document; {htmlResult.reasons.join(', ')}
                </p>
              {/if}
              <div class="doc-html-host" bind:this={htmlHost}></div>
            </div>
          </article>
        {:else}
          <article class="doc-body doc-html-body" bind:this={bodyEl}>
            <div
              class="doc-html-layout"
              class:no-rail={!layoutWide || !trackOpen || htmlCards.length === 0}
            >
              <div class="doc-html-main" bind:this={mainEl}>
                {#if htmlResult.stripped}
                  <p class="doc-html-notice">
                    viewed as a static document; {htmlResult.reasons.join(', ')}
                  </p>
                {/if}
                <div class="doc-html-host" bind:this={htmlHost}></div>
              </div>
              {#if layoutWide && trackOpen && htmlCards.length > 0}
                <aside class="doc-html-track" bind:this={trackEl} aria-label="document comments">
                  {#each htmlCards as card (card.key)}
                    <div
                      class="doc-track-card"
                      style:top={`${noteTops.get(card.key) ?? 0}px`}
                      use:trackCard={card.key}
                    >
                      {@render htmlCard(card)}
                    </div>
                  {/each}
                </aside>
              {/if}
            </div>
            <div class="doc-html-overlay">
              {#each overlayTargets as target (target.ordinal)}
                {@const rect = overlayRects[target.ordinal]}
                <button
                  class="doc-html-add"
                  class:is-active={markOrdinal === target.ordinal}
                  type="button"
                  data-ordinal={target.ordinal}
                  aria-label={`comment on ${target.label}`}
                  style:top={rect === undefined ? null : `${rect.top}px`}
                  style:left={rect === undefined ? null : markerLeft(rect)}
                  onclick={(event) => openHtmlComposer(target, event.currentTarget)}>+</button
                >
              {/each}
              {#if selection !== null && renderedOrdinals.includes(selection.ordinal)}
                <button
                  class="doc-html-pill"
                  type="button"
                  style:top={`${selection.top - 6}px`}
                  style:left={`${selection.left}px`}
                  onclick={(event) => pressPill(event.currentTarget)}
                  ><span class="plus" aria-hidden="true">+</span> comment</button
                >
              {/if}
              {#each wideBlocks as block (block.id)}
                <button
                  class="doc-html-scroll"
                  type="button"
                  aria-label={`Scroll ${block.label} sideways`}
                  style:top={block.top < 0 ? '0px' : `${block.top}px`}
                  style:left={block.left < 0 ? '0px' : `${block.left}px`}
                  onclick={() => scrollSideways(block.element)}>scroll</button
                >
              {/each}
              {#if composing !== null && composingHtml !== null && layoutWide && composerBox !== null}
                <div
                  class="doc-html-compose"
                  bind:this={composerEl}
                  style:top={`${composerBox.top}px`}
                  style:left={`${composerBox.left}px`}
                  style:right={`${composerBox.right}px`}
                >
                  {@render docComposer(writeHtmlComment, `comment on ${composingHtml.label}`, true)}
                </div>
              {/if}
            </div>
            {#if unplaceable.length > 0 || unplaceableDrafts.length > 0}
              <section class="doc-stale">
                <h2>cannot be placed in this version of the document</h2>
                {#each unplaceable as spot (spot.thread.id)}
                  {@const thread = spot.thread}
                  <div class="doc-note doc-quoted">
                    {#if thread.anchor.context.length > 0}
                      <div class="doc-quote">
                        {#each thread.anchor.context as captured, at (at)}<div>
                            {captured}
                          </div>{/each}
                      </div>
                    {:else if thread.anchor.html}
                      <div class="doc-quote"><div>{thread.anchor.html.quote}</div></div>
                    {/if}
                    <p class="doc-why">{spot.why}</p>
                    <div class="doc-notehead">
                      <span class="doc-cc">outdated</span>
                      <div class="rv-acts">
                        {#if statusName(thread.status) === 'resolved'}
                          <button
                            class="rv-a"
                            type="button"
                            onclick={() => void reopenedThread(thread.id)}>reopen</button
                          >
                        {:else}
                          <button
                            class="rv-a"
                            type="button"
                            onclick={() => void resolvedThread(thread.id)}>resolve</button
                          >
                        {/if}
                        <ThreadDelete ondelete={() => void deletedThread(thread.id)} />
                      </div>
                    </div>
                    {#each thread.comments as turn, index (index)}
                      <ThreadTurn
                        {turn}
                        rounds={held.reviews}
                        {index}
                        {now}
                        thread={thread.id}
                        editor={turnEditor}
                      />
                    {/each}
                  </div>
                {/each}
                {#each unplaceableDrafts as placement (placement.draft.id)}
                  {@const draft = placement.draft}
                  <div class="doc-note doc-draft doc-quoted">
                    <div class="doc-notehead">
                      <span class="doc-cc">outdated</span>
                      <div class="rv-acts">
                        <button
                          class="rv-a"
                          type="button"
                          onclick={() => {
                            edit.draftId = draft.id;
                            edit.thread = null;
                            edit.index = null;
                            edit.draft = draft.text;
                          }}>edit</button
                        >
                        <ThreadDelete ondelete={() => deletedDraft(draft.id)} />
                      </div>
                    </div>
                    {#if draft.html !== undefined}
                      <div class="doc-quote"><div>{draft.html.quote}</div></div>
                    {/if}
                    <p class="doc-why">{placement.why ?? 'its anchor is no longer here'}</p>
                    <span class="doc-who">you</span>
                    <span class="doc-where">{draft.html?.label ?? `line ${draft.line}`}</span>
                    <Prose text={draft.text} preserveLines />
                    <span class="doc-cc">drafted</span>
                  </div>
                  {#if edit.draftId === draft.id}
                    {@render draftEditor()}
                  {/if}
                {/each}
              </section>
            {/if}
          </article>
          <!-- The narrow panel sits outside the document body: the body is a
             container-type query container, and a fixed descendant of one is
             positioned against the container's box rather than the viewport. -->
          {#if !layoutWide && panelOpen}
            <div
              class="doc-html-panel"
              role="dialog"
              aria-modal="true"
              aria-label="document comments"
              tabindex="-1"
              bind:this={panelEl}
            >
              <div class="doc-sheet-head">
                <span class="doc-sheet-count"
                  >{panelCards.length} {panelCards.length === 1 ? 'comment' : 'comments'}</span
                >
                <button
                  class="doc-cancel-btn doc-html-panel-close"
                  type="button"
                  onclick={closePanel}>close</button
                >
              </div>
              {#if composing !== null && composingHtml !== null}
                <div class="doc-html-compose" bind:this={composerEl}>
                  {@render docComposer(writeHtmlComment, `comment on ${composingHtml.label}`, true)}
                </div>
              {/if}
              {#each panelCards as card (card.key)}
                {@render htmlCard(card)}
              {/each}
            </div>
          {/if}
        {/if}
      {/if}
    {:else if held.kind === 'markdown' || held.kind === 'text'}
      <!-- A reviewable document: its rendered blocks, each one a comment
         target with a `+` on its own line. A press on the block is the
         whole-section comment; a press on the `+` is a comment at that exact
         line. The always-visible source-line numbers are gone. -->
      <article class="doc-body doc-blocks">
        {#each rows as row (row.line)}
          <!-- The row itself is the target (the maintainer's shape): a pointer press
             opens the composer, and the keyboard reaches it with tabindex +
             Enter. svelte-check wants role=button for that, which would nest
             any link the rendered markdown carries inside a button - so the
             row is a focusable group carrying its own action instead. -->
          <!-- svelte-ignore a11y_no_noninteractive_tabindex -->
          <!-- svelte-ignore a11y_no_noninteractive_element_interactions -->
          <div
            class="doc-block prose"
            class:target={composing?.row === row.line}
            role="group"
            tabindex="0"
            aria-label="comment on this part of the document"
            onclick={(event) => {
              // A link inside the block is the link's, and the `+` is its own
              // target: neither press also opens the block's composer.
              if (event.target instanceof Element && event.target.closest('a, button') !== null)
                return;
              openComposer(row, row.line, 'block');
            }}
            onkeydown={(event) => {
              // The keyboard half of the link rule: a reader tabbed onto a
              // link or the `+` is on that control, and Enter/Space there must
              // reach it - the block answers only its own.
              if (event.target instanceof Element && event.target.closest('a, button') !== null)
                return;
              if (event.key === 'Enter' || event.key === ' ') {
                event.preventDefault();
                openComposer(row, row.line, 'block');
              }
            }}
          >
            <!-- The block's own line is the line-level target: a `+` shown on
               hover or focus, drawn always for a finger. It hangs in the
               sheet's left padding so it marks the line without pushing the
               text. -->
            <button
              class="doc-add"
              type="button"
              aria-label={`comment on line ${row.line}`}
              onclick={(event) => {
                event.stopPropagation();
                openComposer(row, row.line, 'line');
              }}>+</button
            >
            <div class="doc-block-body">
              {#if row.html !== null}
                <!-- The rendered markdown, which `renderProseTargets` produced
                   from escaped input: the same renderer and the same rules
                   the chat's own Prose draws with, raw HTML off. -->
                <!-- eslint-disable-next-line svelte/no-at-html-tags -->
                {@html row.html}
              {:else}
                <span class="doc-raw">{row.text === '' ? ' ' : row.text}</span>
              {/if}
            </div>
          </div>
          {#each threadsUnder(row) as heldThread (heldThread.thread.id)}
            {@const thread = heldThread.thread}
            {#if statusName(thread.status) === 'resolved' && !opened.has(thread.id)}
              <ResolvedMarker
                first={thread.comments[0]?.text ?? ''}
                where={`${thread.anchor.path.split('/').pop() ?? ''} · line ${heldThread.line}`}
                onopen={() => opened.add(thread.id)}
              />
            {:else}
              <!-- Every turn the thread carries, so an agent's reply reads
                 beside the comment it answered after a revision. -->
              <div class="doc-note" class:doc-outdated={heldThread.stale}>
                <div class="doc-notehead">
                  {#if heldThread.movedFrom !== null}
                    <span class="doc-movedfrom">moved from {heldThread.movedFrom}</span>
                  {/if}
                  {#if heldThread.stale}
                    <span class="doc-cc">outdated</span>
                  {/if}
                  <div class="rv-acts">
                    {#if statusName(thread.status) === 'resolved'}
                      <button
                        class="rv-a"
                        type="button"
                        onclick={() => void reopenedThread(thread.id)}>reopen</button
                      >
                      <button class="rv-a" type="button" onclick={() => opened.delete(thread.id)}
                        >collapse</button
                      >
                    {:else}
                      <button
                        class="rv-a"
                        type="button"
                        onclick={() => void resolvedThread(thread.id)}>resolve</button
                      >
                    {/if}
                    <ThreadDelete ondelete={() => void deletedThread(thread.id)} />
                  </div>
                </div>
                {#each thread.comments as turn, index (index)}
                  <ThreadTurn
                    {turn}
                    rounds={held.reviews}
                    {index}
                    {now}
                    thread={thread.id}
                    editor={turnEditor}
                  />
                {/each}
              </div>
            {/if}
          {/each}
          {#each drafts.filter((draft) => holdsDraft(row, draft)) as draft (draft.id)}
            <div class="doc-note doc-draft">
              <span class="doc-who">you</span>
              <span class="doc-where">line {draft.line}</span>
              <Prose text={draft.text} preserveLines />
              <span class="doc-cc">drafted</span>
              <div class="rv-acts">
                <button
                  class="rv-a"
                  type="button"
                  onclick={() => {
                    edit.draftId = draft.id;
                    edit.thread = null;
                    edit.index = null;
                    edit.draft = draft.text;
                  }}>edit</button
                >
                <ThreadDelete ondelete={() => deletedDraft(draft.id)} />
              </div>
            </div>
            {#if edit.draftId === draft.id}
              {@render draftEditor()}
            {/if}
          {/each}
          {#if composing?.row === row.line}
            {@render docComposer(
              () => writeComment(row),
              composing?.target === 'line'
                ? `comment on line ${composing.line}`
                : 'comment on this part of the document',
            )}
          {/if}
        {/each}

        <!-- **Only a thread with nowhere to draw collects here.** One the
           revision could not re-find draws at its captured line inline,
           marked; this section is for the anchor whose line the document
           no longer reaches, and its sentence says why. -->
        {#if unplaceable.length > 0}
          <section class="doc-stale">
            <h2>cannot be placed in this version of the document</h2>
            {#each unplaceable as heldThread (heldThread.thread.id)}
              {@const thread = heldThread.thread}
              <div class="doc-note doc-quoted">
                {#if thread.anchor.context.length > 0}
                  <div class="doc-quote">
                    {#each thread.anchor.context as captured, at (at)}<div>{captured}</div>{/each}
                  </div>
                {/if}
                <p class="doc-why">{heldThread.why}</p>
                <div class="doc-notehead">
                  <span class="doc-cc">outdated</span>
                  <div class="rv-acts">
                    {#if statusName(thread.status) === 'resolved'}
                      <button
                        class="rv-a"
                        type="button"
                        onclick={() => void reopenedThread(thread.id)}>reopen</button
                      >
                    {:else}
                      <button
                        class="rv-a"
                        type="button"
                        onclick={() => void resolvedThread(thread.id)}>resolve</button
                      >
                    {/if}
                    <ThreadDelete ondelete={() => void deletedThread(thread.id)} />
                  </div>
                </div>
                {#each thread.comments as turn, index (index)}
                  <ThreadTurn
                    {turn}
                    rounds={held.reviews}
                    {index}
                    {now}
                    thread={thread.id}
                    editor={turnEditor}
                  />
                {/each}
              </div>
            {/each}
          </section>
        {/if}
      </article>
    {:else}
      <p class="doc-said">{otherLine(held.kind)}</p>
    {/if}

    {#if said !== null}
      <p class="doc-said">{said}</p>
    {/if}
  </div>

  <!-- **The door is the hand-off's answer.** A parked call is answered on the
       docked deck; a deep link has no call to answer. The bottom slot draws,
       in order: the deck while an ask is parked, the finish line after an
       answer, or the deep link's one done - never during a Not now beat,
       when the ask may already have left and the viewer is on its way out. -->
  {#if parkedHandoff !== null && finishState.kind !== 'done'}
    <HandoffAsk
      reason={parkedHandoff.reason}
      bind:notes={feedbackText}
      rows={2}
      placeholder="feedback on the document..."
      ariaLabel="feedback on the document"
      {dictation}
      {dictate}
      take={composer.take}
      phase={deckPhase}
      wire={rowWire}
      silent={rowSilent}
      opening={feedbackOpening}
      answers={!feedbackTakeOpen}
      line={deckStatusLine}
      hint={handoffHint}
      hintWarn={feedbackHint && feedbackText.trim() === ''}
      field={(el: HTMLElement | null) => {
        feedbackField = el;
      }}
      holdable={true}
      onpress={onFeedbackMic}
      onhold={onFeedbackMic}
      panel={feedbackPanel}
      onabandon={() => {
        landing.drop();
        dictate.act('cancel');
        if (takeIn === 'feedback') {
          takeIn = null;
          takeAsk = null;
        }
      }}
      ondismiss={() => {
        deckLine = null;
      }}
      primaryLabel={finishState.kind === 'sending' && finishState.answer === 'approve'
        ? 'approving...'
        : 'Approve'}
      primaryDisabled={finishState.kind === 'sending' || pendingAnswer !== null}
      onprimary={() => void answer('approve')}
      showFeedback="always"
      feedbackLabel={finishState.kind === 'sending' && finishState.answer === 'feedback'
        ? 'sending...'
        : 'send feedback'}
      feedbackDisabled={finishState.kind === 'sending' || pendingAnswer !== null}
      onfeedback={(text: string) => {
        if (text === '') {
          feedbackHint = true;
          feedbackField?.focus();
          return;
        }
        void answer('feedback');
      }}
      notNowDisabled={pendingAnswer !== null || finishState.kind === 'sending'}
      onnotnow={(text: string) => void notNow(text)}
    />
  {:else if finishState.kind === 'done'}
    <p class="doc-left">{finishLine}</p>
  {:else if held.state !== 'reading' && pendingAnswer !== 'not_now'}
    <div class="doc-bottom" class:doc-deep={drafts.length > 0}>
      {#if deckLine !== null}
        <p class="doc-said" style="margin: 0; text-align: left">{deckLine.text}</p>
      {:else if finishState.kind === 'refused'}
        <p class="doc-said" style="margin: 0; text-align: left">{finishState.why}</p>
      {:else if feedbackBox && feedbackOpening}
        <div class="hf-line muted">
          <span class="hf-ring" aria-hidden="true"></span>opening the microphone...
        </div>
      {:else if feedbackBox && !feedbackOpeningPending && feedbackStatusLine !== null}
        <div class="hf-line {feedbackStatusLine.tone}">{feedbackStatusLine.text}</div>
      {/if}
      {#if drafts.length > 0}
        <div class="line" class:takeline={takeIn === 'feedback' && rowPhase !== null}>
          {#if takeIn === 'feedback' && rowPhase !== null}
            <TakeCard
              take={composer.take}
              wire={rowWire}
              phase={rowPhase}
              oncancel={() => {
                landing.drop();
                dictate.act('cancel');
                if (takeIn === 'feedback') {
                  takeIn = null;
                  takeAsk = null;
                }
              }}
              spread
              silent={rowSilent}
            />
          {:else}
            <Field
              editor="nowhere"
              class="rv-txarea"
              rows={2}
              placeholder="feedback on the document..."
              aria={{ label: 'feedback on the document' }}
              bind:value={feedbackText}
              field={(el: HTMLElement | null) => {
                feedbackField = el;
              }}
            />
          {/if}
        </div>
      {/if}
      <div class="rv-finishacts">
        <button
          class="hf-btn p"
          type="button"
          disabled={finishState.kind === 'sending' || feedbackTakeOpen}
          onclick={() => void done()}>done{drafts.length > 0 ? ` (${drafts.length})` : ''}</button
        >
        {#if dictation && drafts.length > 0}
          <DictateControl {dictate} onpress={onFeedbackMic} onhold={onFeedbackMic} />
        {/if}
        {#if feedbackBox}{@render feedbackPanel()}{/if}
      </div>
    </div>
  {/if}
</main>
