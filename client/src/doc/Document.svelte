<script lang="ts">
  /**
   * The document viewer: one route, one document, every state drawn.
   *
   * The address is the document (the seat and its resolved path), so a
   * hand-off's Open raises this page and a thread's deep link reopens it.
   * What it draws is the read's answer: markdown as the chat's own prose,
   * text as text, a PDF in the surface's viewer, anything else as itself,
   * and a refusal in the server's own sentence.
   *
   * **A reviewable document draws as its rendered BLOCKS, each one a
   * comment target with a hover `+` on its own line**: a press on the block
   * comments on the whole section, a press on the `+` comments on that
   * exact line with the line first in its captured context. A plain-text
   * document has no blocks, so its rows are its lines.
   *
   * **Threads draw where this version lets them.** The server re-anchors
   * each doc thread by its first captured line, the way a code thread is
   * re-anchored; the viewer draws a moved thread at its new line, one the
   * revision left behind at its captured line marked outdated, and only a
   * thread whose line is past the document collects at the end with the
   * reason.
   *
   * **The door is the hand-off's answer.** The drafts are filed as one
   * review through the same commands a code review rides, and the parked
   * call is released with **approve** or **send feedback** - each with the
   * one feedback box, which is also the review's description - so the agent
   * hears the reading's result and never reads a bare done as approval.
   */
  import { onDestroy } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';

  import { report, type Connection } from '../socket';
  import { mintPromptId } from '../wire/ids';
  import { DOC_PANEL_STATE, goTo, isDocPanelState } from '../routes';
  import Prose from '../chat/Prose.svelte';
  import { echoes } from '../chat/echoes.svelte';
  import { subjectKey, type DocumentKind, type ServerMessage } from '../protocol';
  import { boxKey } from '../composer/box.svelte';
  import {
    bindPushToTalk,
    Dictation,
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
  import { Landing } from '../composer/landing';
  import TakeCard from '../composer/TakeCard.svelte';
  import { joined, noticeLine } from '../composer/view';
  import { composerFrom } from '../composer/wire';
  import type { ReplyBox, TurnEditor, Voice } from '../review/boxes';
  import ResolvedMarker from '../review/ResolvedMarker.svelte';
  import ThreadDelete from '../review/ThreadDelete.svelte';
  import ThreadTurn from '../review/ThreadTurn.svelte';
  import { statusName } from '../review/view';
  import {
    deleteCommand,
    statusCommand,
    submitCommand,
    upsertCommand,
    withEditedTurn,
  } from '../review/write';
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
    lineContext,
    linesOf,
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
    placeHtmlThreads,
    sanitizeDocument,
    wideBlockCandidates,
  } from './html';
  import type { HtmlAnchor, HtmlTarget } from './html-types';
  import { placeHtmlDrafts, type DocDraftPlacement } from './draft-placement';
  import { watchDocument, type DocRead } from './live';
  import Pdf from './Pdf.svelte';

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

  /** One numbered badge: the target's ordinal in document order and its name. */
  interface HtmlBadge {
    ordinal: number;
    number: number;
    label: string;
    count: number;
    name: string;
  }

  /** One card in the HTML rail or panel: a placed thread or a draft. */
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
   *  rest stay in `htmlTargets` for placement and the rail. */
  const overlayTargets = $derived(
    htmlTargets.filter((target) => renderedOrdinals.includes(target.ordinal)),
  );
  let overlayRects = $state.raw<Record<number, HtmlRect>>({});
  let wideBlocks = $state.raw<HtmlWideBlock[]>([]);
  let hoveredOrdinal = $state<number | null>(null);
  let activeOrdinal = $state<number | null>(null);
  let composingHtml = $state.raw<HtmlTarget | null>(null);
  let composingAnchor = $state.raw<HtmlAnchor | null>(null);
  let panelOpen = $state(false);
  let panelClosing = $state(false);
  let panelOrdinal = $state<number | null>(null);
  let panelEl = $state<HTMLElement | null>(null);
  let panelOpener: HTMLElement | null = null;
  let layoutWide = $state(true);
  let lastLayoutWide = true;
  /** The body's content-box width, read by the ResizeObserver. */
  let layoutContentWidth: number | null = null;

  /** The scope this document's comments are stored under. */
  const scope = $derived(docScope(held.path ?? path));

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

  /**
   * Every thread where this version lets it draw: a landing the server
   * re-found draws at its line, one the revision left nowhere draws stale
   * at its captured line, and only a line the document no longer reaches
   * has no place at all. HTML and SVG threads are placed by the client
   * against the rendered DOM, key first then the scored quote.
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
    return placeThreads(held.threads, lines.length);
  });

  /** The comment targets: rendered blocks for markdown, lines for text. */
  const rows = $derived(
    htmlKind !== null ? [] : held.kind === 'text' ? rowsOf(text, 'text') : rowsOf(text, 'markdown'),
  );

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

  /** Numbered badges: one per target holding at least one thread, in order. */
  const htmlBadges = $derived.by((): HtmlBadge[] => {
    if (htmlKind === null || !held.reviewable) return [];
    const counts: Record<number, number> = {};
    for (const spot of placed) {
      const line = spot.line;
      if (line === null) continue;
      counts[line] = (counts[line] ?? 0) + 1;
    }
    for (const spot of placedDrafts) {
      counts[spot.ordinal] = (counts[spot.ordinal] ?? 0) + 1;
    }
    const badges: HtmlBadge[] = [];
    let number = 0;
    for (const target of htmlTargets) {
      if (!renderedOrdinals.includes(target.ordinal)) continue;
      const count = counts[target.ordinal] ?? 0;
      if (count === 0) continue;
      number += 1;
      badges.push({
        ordinal: target.ordinal,
        number,
        label: target.label,
        count,
        name: count === 1 ? `Comment on ${target.label}` : `${count} comments on ${target.label}`,
      });
    }
    return badges;
  });

  /** Rail and panel cards: ordered by target ordinal, then creation. */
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

  /** The N the narrow comments control names. */
  const htmlCommentCount = $derived(
    placed.filter((spot) => spot.line !== null).length + placedDrafts.length,
  );

  /** **A rail appears or leaves with its cards.** The body's width does not
   *  change when the rail column is added or removed, so the body's
   *  ResizeObserver stays silent; re-measure the overlay from here. */
  let railShown = false;
  $effect(() => {
    const shown = htmlCards.length > 0;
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
      activeOrdinal = null;
      panelOrdinal = null;
      hoveredOrdinal = null;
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
      activeOrdinal = null;
      panelOrdinal = null;
      hoveredOrdinal = null;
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
      activeOrdinal = null;
      panelOrdinal = null;
      hoveredOrdinal = null;
      return;
    }
    const previous = htmlTargets;
    const targets = collectTargets(root);
    htmlTargets = targets;
    activeOrdinal = remapSelected(activeOrdinal, previous, targets);
    panelOrdinal = remapSelected(panelOrdinal, previous, targets);
    hoveredOrdinal = remapSelected(hoveredOrdinal, previous, targets);
    readLayoutWide();
    measureAll(targets);
  });

  /** The targets' text stream, as anchor capture and placement read it. */
  function targetStream(targets: readonly HtmlTarget[]): string {
    return targets.map((target) => target.quote).join(' ');
  }

  function targetOffset(targets: readonly HtmlTarget[], target: HtmlTarget): number {
    let sum = 0;
    for (const other of targets) {
      if (other.ordinal < target.ordinal) sum += other.quote.length;
    }
    return sum + (target.ordinal - 1);
  }

  function targetOccurrence(targets: readonly HtmlTarget[], target: HtmlTarget): number {
    let occurrence = 1;
    for (const other of targets) {
      if (other.ordinal < target.ordinal && other.quote === target.quote) occurrence += 1;
    }
    return occurrence;
  }

  /** The placement scorer's three signals: context before, context after,
   *  and the quote's occurrence among its repeats. */
  function anchorScore(
    targets: readonly HtmlTarget[],
    candidate: HtmlTarget,
    anchor: HtmlAnchor,
  ): number {
    const stream = targetStream(targets);
    const offset = targetOffset(targets, candidate);
    const before = stream.slice(Math.max(0, offset - anchor.prefix.length), offset);
    const after = stream.slice(
      offset + candidate.quote.length,
      offset + candidate.quote.length + anchor.suffix.length,
    );
    let score = 0;
    if (before.endsWith(anchor.prefix)) score += 1;
    if (after.startsWith(anchor.suffix)) score += 1;
    if (targetOccurrence(targets, candidate) === anchor.occurrence) score += 1;
    return score;
  }

  /** The best-scoring candidate; a match keeps the composer open even when a
   *  repeated quote leaves placement ambiguous. */
  function bestCandidate(
    targets: readonly HtmlTarget[],
    candidates: readonly HtmlTarget[],
    anchor: HtmlAnchor | null,
  ): HtmlTarget | undefined {
    const first = candidates[0];
    if (first === undefined || anchor === null || candidates.length === 1) return first;
    let best = first;
    let highest = anchorScore(targets, first, anchor);
    for (const candidate of candidates.slice(1)) {
      const score = anchorScore(targets, candidate, anchor);
      if (score > highest) {
        highest = score;
        best = candidate;
      }
    }
    return best;
  }

  /** Resolve a composer's target against the current target list: identity
   *  first, then its key, then the scored quote - never requiring a unique
   *  quote, so a keyless target whose text repeats keeps its composer open. */
  function resolveComposingTarget(
    at: HtmlTarget,
    anchor: HtmlAnchor | null,
    targets: readonly HtmlTarget[],
  ): HtmlTarget | undefined {
    const same = targets.find((target) => target === at);
    if (same !== undefined) return same;
    const quote = anchor?.quote ?? at.quote;
    if (at.key !== null) {
      const keyed = targets.filter((target) => target.key !== null && target.key === at.key);
      if (keyed.length > 0) {
        const matching = keyed.filter((target) => target.quote === quote);
        return bestCandidate(targets, matching.length > 0 ? matching : keyed, anchor);
      }
    }
    const candidates = targets.filter((target) => target.quote === quote);
    if (candidates.length === 0) return undefined;
    if (candidates.length === 1) return candidates[0];
    return bestCandidate(targets, candidates, anchor);
  }

  /** Carry an active or panel ordinal across a content revision by its
   *  target's anchor, clearing it when the target is gone. */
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
    return found === undefined ? null : found.ordinal;
  }

  /** **The composer's anchor belongs to the revision it was captured on.**
   *  A content revision re-adopts the document and rebuilds its targets; the
   *  open composer re-resolves its target by identity, then by key, then by
   *  its scored quote, recaptures the anchor, and closes only when no
   *  candidate matches. */
  $effect(() => {
    const at = composingHtml;
    const result = htmlResult;
    if (at === null || result === null) return;
    const targets = htmlTargets;
    const anchor = composingAnchor;
    const found = resolveComposingTarget(at, anchor, targets);
    if (found === undefined) {
      closeComposer();
      return;
    }
    if (found !== at) {
      composingHtml = found;
      composing = { row: found.ordinal, line: found.ordinal, target: 'block' };
      composingAnchor = captureAnchor(found, targets);
    }
  });

  /** The hover or focus band inside the shadow root: one attribute per target. */
  $effect(() => {
    if (held.reviewable !== true) return;
    const targets = htmlTargets;
    const active = activeOrdinal;
    const hovered = hoveredOrdinal;
    for (const target of targets) {
      if (target.ordinal === active || target.ordinal === hovered) {
        target.element.setAttribute('data-forge-active', '');
      } else {
        target.element.removeAttribute('data-forge-active');
      }
    }
  });

  /** Hover, focus and presses inside the shadow root, resolved by identity. */
  $effect(() => {
    const host = htmlHost;
    if (host === null || held.reviewable !== true) return;
    const over = (event: Event): void => {
      const target = targetOfEvent(event);
      if (target !== null) hoveredOrdinal = target.ordinal;
    };
    const out = (event: Event): void => {
      const target = targetOfEvent(event);
      if (target !== null && hoveredOrdinal === target.ordinal) hoveredOrdinal = null;
    };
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
      if (target !== null) openHtmlComposer(target);
    };
    host.addEventListener('pointerover', over);
    host.addEventListener('pointerout', out);
    host.addEventListener('focusin', over);
    host.addEventListener('focusout', out);
    host.addEventListener('click', click);
    // A details opening or closing inside the shadow root changes which
    // targets draw overlays; re-measure on its capture-phase toggle.
    const root = host.shadowRoot;
    const onToggle = (): void => {
      queueMeasure();
    };
    root?.addEventListener('toggle', onToggle, true);
    return () => {
      host.removeEventListener('pointerover', over);
      host.removeEventListener('pointerout', out);
      host.removeEventListener('focusin', over);
      host.removeEventListener('focusout', out);
      host.removeEventListener('click', click);
      root?.removeEventListener('toggle', onToggle, true);
    };
  });

  /** Resize re-measures the overlay and the wide blocks, once a frame at
   *  most. The overlay's coordinates are relative to the document body and
   *  scroll-invariant, so scrolling needs no re-measure. */
  $effect(() => {
    const reflow = (): void => {
      const flipped = readLayoutWide();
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
        const flipped = readLayoutWide(width);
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
      if (panelOpen) dropPanel();
      panelClosing = false;
    };
    window.addEventListener('popstate', restore);
    return () => window.removeEventListener('popstate', restore);
  });

  // **A remount strands nothing.** Leaving the viewer with the panel open
  // on its own history entry pops it on the way out, so it cannot swallow
  // the next Back. A buried entry is left to the shell's popstate handler,
  // which steps over any document-panel state it lands on; no listener is
  // left behind here for a pop that may never come.
  onDestroy(() => {
    if (!panelOpen || panelClosing) return;
    if (historyHoldsPanel()) history.back();
  });

  /** The narrow dialog takes the keyboard when it opens, or when it moves
   *  to another target's cards. */
  $effect(() => {
    if (!panelOpen) return;
    void panelOrdinal;
    if (panelEl !== null) panelEl.focus();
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
  let commentText = $state('');
  /** The box whose take is running, stamped when the take starts: it is what
   *  says the take goes with that box and lands only there. */
  let takeIn = $state<number | 'feedback' | 'edit' | null>(null);
  /** The exact line and target the open block composer was on, kept with the
   *  take so words that land after the box closed reopen where the reader
   *  was - a line comment must not come back as a section comment. */
  let takeLine = $state<number | null>(null);
  let takeTarget = $state<'block' | 'line'>('block');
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

  /** The resolved comments the reader opened back up: collapsed by default,
   *  the same rule every surface keeps. */
  const opened = new SvelteSet<string>();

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
      takeLine = composing?.line ?? null;
      takeTarget = composing?.target ?? 'block';
      dictateLine = null;
      // The arm this take's landing waits on, set at the press, on the seat
      // the take belongs to, with the notice the record was already showing -
      // which the memory skips rather than spending the arm on.
      landing.arm(boxKey(slot), composer.notice);
    },
    // A capture the socket drops takes its arm with it: no notice will spend
    // it, and the stored proof is the reload path.
    onDropped: () => landing.drop(),
    onLine: (line) => {
      // No landing is coming for a take that drew a line: the arm goes with
      // the failure.
      dictateLine = line;
      landing.drop();
    },
    onRefused: (line) => {
      dictateLine = line;
    },
  });

  const rowPhase = $derived(takePhase(dictate, composer.take, slot));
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
    },
    press: () => {
      pressedEdit = true;
    },
    hold: () => {
      pressedEdit = true;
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
    edit.line = pressedEdit || takeIn === 'edit' ? blockLine : null;
  });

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
    // Whose words these are is settled now, open box or not: the record hands
    // the same notice over on every write.
    landing.placed(composer.notice);
    if (takeIn === null) return;
    if (takeIn === 'edit') {
      edit.draft = joined(edit.draft, words);
      editField?.focus();
      return;
    }
    if (takeIn === 'feedback') {
      feedbackText = joined(feedbackText, words);
      feedbackField?.focus();
      return;
    }
    // The words were submitted: a box closed or moved between the release
    // and the landing is opened again at the row that began the take, where
    // the reader sees them, rather than the drop being silent.
    if (composing?.row !== takeIn) {
      const line = takeLine ?? takeIn;
      composing = { row: takeIn, line, target: takeTarget };
      if (htmlKind !== null) {
        const target = htmlTargets.find((candidate) => candidate.ordinal === line) ?? null;
        composingHtml = target;
        composingAnchor = target === null ? null : captureAnchor(target, htmlTargets);
      }
    }
    commentText = joined(commentText, words);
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
  });

  // The line a take owes - this page's own about the attempt, or the record's
  // about a take the page watched - under the box it belongs to.
  const blockLine = $derived(
    dictateLine ?? noticeLine(composer.notice, landing.holds(composer.notice)),
  );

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
    // A take already running keeps its box, so the key's release can end it.
    if (takeIn !== null) {
      return takeIn === 'feedback' ? 'feedback' : takeIn === 'edit' ? 'edit' : 'composing';
    }
    if (held.path !== null && drafts.length > 0) return 'feedback';
    return held.path !== null && handoff !== null ? 'feedback' : null;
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

  /**
   * The key that belongs to this box: a live take consumes Esc wherever the
   * focus is, and the settings panel is what the next Escape closes - the
   * same rule the composer's box applies to its own.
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
      if (dictate.take !== null || dictate.opening || dictate.held) {
        event.preventDefault();
        event.stopPropagation();
        landing.drop();
        dictate.act('cancel');
        return;
      }
      if (dictate.panel) {
        event.preventDefault();
        event.stopPropagation();
        dictate.panel = false;
        // The box the take's mic belongs to gets the caret back.
        (pressedFeedback ? feedbackField : field)?.focus();
        return;
      }
      if (panelOpen) {
        event.preventDefault();
        event.stopPropagation();
        closePanel();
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
      if (finishState.kind !== 'sending' || finishState.answer === 'done') return;
      finishState = { kind: 'refused', answer: finishState.answer, why: message.why };
    });
  });

  /** Whether this page has been destroyed, which a pending return checks
   *  before it moves the app out from under whatever the reader is on. */
  let left = false;
  $effect(() => {
    return () => {
      left = true;
    };
  });

  /** Open the composer on a rendered block, or on its own source line. A
   *  press on the block is the whole-section comment; a press on its `+` is
   *  a comment at that exact line. */
  function openComposer(row: DocRow, line: number, target: 'block' | 'line'): void {
    const same =
      composing?.row === row.line && composing.line === line && composing.target === target;
    composing = same ? null : { row: row.line, line, target };
    composingHtml = null;
    composingAnchor = null;
    commentText = '';
    // The panel was opened off the box that is going; it goes with it.
    dictate.panel = false;
  }

  /** Close the composer, whatever target it was on. Cancel is a close, not a
   *  press on the block: a line comment must not reopen as a section one. */
  function closeComposer(): void {
    composing = null;
    composingHtml = null;
    composingAnchor = null;
    commentText = '';
    dictate.panel = false;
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

  /** Read whether the sheet is wide (the rail) or narrow (the panel), and
   *  whether this call flipped it wide (the narrow panel goes with it). */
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

  /**
   * Measure every target and wide block relative to the document body: the
   * overlay buttons sit in the body's coordinates, and only a block that
   * outgrows its column earns the sideways door. Targets that do not draw
   * stay in the list for placement and the rail, but earn no overlay.
   */
  function measureAll(targets: readonly HtmlTarget[] = htmlTargets): void {
    const base = bodyEl?.getBoundingClientRect();
    const originTop = base?.top ?? 0;
    const originLeft = base?.left ?? 0;
    const rects: Record<number, HtmlRect> = {};
    const shown: number[] = [];
    for (const target of targets) {
      if (!targetRendered(target.element)) continue;
      shown.push(target.ordinal);
      const rect = target.element.getBoundingClientRect();
      rects[target.ordinal] = {
        top: rect.top - originTop,
        left: rect.left - originLeft,
        width: rect.width,
        height: rect.height,
      };
    }
    overlayRects = rects;
    renderedOrdinals = shown;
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

  /** Open the HTML composer on a target, capturing its anchor at open time. */
  function openHtmlComposer(target: HtmlTarget): void {
    const same = composing?.row === target.ordinal && composingHtml?.ordinal === target.ordinal;
    if (same) {
      closeComposer();
      return;
    }
    composing = { row: target.ordinal, line: target.ordinal, target: 'block' };
    composingHtml = target;
    composingAnchor = captureAnchor(target, htmlTargets);
    commentText = '';
    dictate.panel = false;
  }

  /** Write one HTML comment: a draft carrying its captured hybrid anchor. */
  function writeHtmlComment(): void {
    const written = commentText.trim();
    const at = composingHtml;
    const html = composingAnchor;
    if (written === '' || held.path === null || at === null || html === null) return;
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
    composingHtml = null;
    composingAnchor = null;
    commentText = '';
  }

  /** **The overlay markers start past the target's right edge**, so a tall
   *  target - a scaled SVG text box, for one - never lies under the `+` door
   *  or its numbered badge. The body's right padding reserves the gutter the
   *  markers sit in, so they stay inside the body and unclipped. */
  const MARKER_GAP = 4;
  function markerLeft(rect: HtmlRect): string {
    return `${rect.left + rect.width + MARKER_GAP}px`;
  }

  /** Highlight a target's card and bring the target into view. */
  function selectOrdinal(ordinal: number): void {
    activeOrdinal = ordinal;
    const target = htmlTargets.find((candidate) => candidate.ordinal === ordinal);
    if (target === undefined) return;
    if (typeof target.element.scrollIntoView === 'function') {
      target.element.scrollIntoView({ block: 'nearest' });
    }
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

  /** A badge's press: wide scrolls its rail card; narrow opens the panel. */
  function pressBadge(ordinal: number, trigger: HTMLElement | null): void {
    activeOrdinal = ordinal;
    if (layoutWide) {
      const card = document.querySelector<HTMLElement>(
        `.doc-html-rail [data-ordinal="${ordinal}"]`,
      );
      if (card !== null && typeof card.scrollIntoView === 'function') {
        card.scrollIntoView({ block: 'nearest' });
      }
      return;
    }
    if (panelOpen && panelOrdinal === ordinal) {
      closePanel();
      return;
    }
    openPanel(ordinal, trigger);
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
    return isDocPanelState(history.state);
  }

  /** Open the narrow panel, taking one history entry so Back closes it. */
  function openPanel(ordinal: number | null, trigger: HTMLElement | null): void {
    panelOpener =
      trigger ?? (document.activeElement instanceof HTMLElement ? document.activeElement : null);
    if (!panelOpen) {
      history.pushState({ ...historyState(), [DOC_PANEL_STATE]: true }, '', location.href);
      panelClosing = false;
    }
    panelOpen = true;
    panelOrdinal = ordinal;
    if (ordinal !== null) {
      activeOrdinal = ordinal;
      if (typeof requestAnimationFrame === 'function') {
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

  /** Where focus goes when the panel closes and its opener is gone: the
   *  narrow comments control while comments remain, else the remaining badge
   *  nearest the target the panel showed, else the focusable sheet. */
  function focusAfterPanel(ordinal: number | null): void {
    const control = document.querySelector<HTMLElement>('.doc-html-comments');
    if (control !== null) {
      control.focus();
      return;
    }
    const badgeElements = [...document.querySelectorAll<HTMLElement>('.doc-html-badge')];
    const firstBadge = badgeElements[0];
    if (firstBadge !== undefined) {
      let best = firstBadge;
      let bestDelta = Infinity;
      htmlBadges.forEach((badge, index) => {
        const element = badgeElements[index];
        if (element === undefined) return;
        const delta = ordinal === null ? 0 : Math.abs(badge.ordinal - ordinal);
        if (delta < bestDelta) {
          bestDelta = delta;
          best = element;
        }
      });
      best.focus();
      return;
    }
    const sheet = document.querySelector<HTMLElement>('.doc-page');
    if (sheet !== null) {
      if (!sheet.hasAttribute('tabindex')) sheet.setAttribute('tabindex', '-1');
      sheet.focus();
    }
  }

  /** The close itself: no history, just the state and the keyboard. */
  function dropPanel(): void {
    const wasOpen = panelOpen;
    const ordinal = panelOrdinal;
    panelOpen = false;
    panelOrdinal = null;
    const opener = panelOpener;
    panelOpener = null;
    if (!wasOpen) return;
    if (opener !== null && opener.isConnected) {
      opener.focus();
      return;
    }
    focusAfterPanel(ordinal);
  }

  /** Close the panel and step back over its history entry, when it has one. */
  function closePanel(): void {
    dropPanel();
    if (historyHoldsPanel()) {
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
    composingHtml = null;
    composingAnchor = null;
    commentText = '';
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
  }

  /** The retraction of a filed thread, wherever its card is drawn. */
  async function deletedThread(threadId: string): Promise<void> {
    await put(deleteCommand(slot, scope, threadId));
  }

  /** Open a resolved comment back up: the status write every surface's
   *  reopen rides. */
  async function reopenedThread(threadId: string): Promise<void> {
    await put(statusCommand(slot, scope, threadId, 'Open'));
  }

  /** Resolve one comment: the reader's act, never the agent's reply. */
  async function resolvedThread(threadId: string): Promise<void> {
    await put(statusCommand(slot, scope, threadId, 'Resolved'));
  }

  /** The retraction of a local draft: off the shelf, and out of the store. */
  function deletedDraft(draftId: string): void {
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

  /**
   * File the drafts as one review, through the same command a code review
   * rides. A refusal keeps the drafts and says why, and `null` means the
   * answer is not to be sent - nothing is answered until the review landed.
   */
  async function fileDrafts(answer: Finish): Promise<{
    reviewId: string | null;
    number: number | null;
  } | null> {
    // **A review already filed by a refused answer is still this round's.**
    // The drafts went with the filing, so a retry has nothing to submit; it
    // must answer with the review the first press filed rather than telling
    // the agent a review exists and handing it no id.
    if (drafts.length === 0 && filedReview !== null) return filedReview;
    let reviewId: string | null = null;
    let number: number | null = null;
    if (held.path !== null && drafts.length > 0) {
      const ids = drafts.map((draft) => draft.id);
      let filed: unknown;
      const summary = feedbackText.trim();
      try {
        filed = await connection.dispatch(
          submitCommand(slot, scope, ids, summary === '' ? null : summary),
          slot,
        );
      } catch (why) {
        finishState = { kind: 'refused', answer, why: reasonOf(why) };
        return null;
      }
      if (typeof filed === 'string') {
        finishState = { kind: 'refused', answer, why: filed };
        return null;
      }
      if (filed === null || filed === undefined) {
        finishState = { kind: 'refused', answer, why: 'the review could not be filed' };
        return null;
      }
      clearDrafts(scope, ids);
      draftsVersion += 1;
      const held = filed as { id?: unknown; number?: unknown };
      reviewId = typeof held.id === 'string' ? held.id : null;
      number = typeof held.number === 'number' ? held.number : null;
      filedReview = { reviewId, number };
      // **The nudge the view this client replaced sent on its own drop**, so
      // the chat shows the review to the reader AND reaches the agent - one
      // line, not the comments - with the document's scope named. It stands
      // alone: a reload mounts the viewer with no hand-off to answer, so no
      // following answer can be promised, and it names no review tool.
      if (number !== null) {
        try {
          // The filed review's nudge is this client's own send, so the id is
          // remembered before it leaves. The chat column is not drawn on this
          // page, though: a parked reader's place is left to reopen rather
          // than carried to the foot, which is the rule stated for the
          // column's own surfaces in the book's session page.
          const uuid = mintPromptId();
          echoes.remember(boxKey(slot), uuid);
          void connection.dispatch(
            {
              prompt_under: {
                key: slot,
                text: `Review #${number} ready on the document - scope ${scope}. Read it back under that scope.`,
                attachments: [],
                uuid,
                source: 'you',
              },
            },
            slot,
          );
        } catch {
          // The review is filed either way; a nudge that could not leave is
          // the reader's own line missing, never a lost review.
        }
      }
    }
    return { reviewId, number };
  }

  /**
   * Answer the parked hand-off: **approve** or **send feedback**, each with
   * the feedback box's words and the review the finish filed. Done is not
   * one of them - a reader who presses neither leaves the call parked, and
   * the agent learns nothing it could read as approval.
   *
   * **Send feedback needs words**, and the button says so rather than
   * disabling: a native disabled button leaves the tab order and explains
   * nothing, so an empty press draws the requirement beside the box and
   * sends nothing.
   */
  async function answer(outcome: 'approve' | 'feedback'): Promise<void> {
    if (outcome === 'feedback' && feedbackText.trim() === '') {
      feedbackHint = true;
      feedbackField?.focus();
      return;
    }
    feedbackHint = false;
    finishState = { kind: 'sending', answer: outcome };
    const filed = await fileDrafts(outcome);
    if (filed === null) return;
    if (handoff !== null) {
      const note = feedbackText.trim();
      try {
        await connection.dispatch(
          {
            answer_document_hand_off: {
              key: slot,
              id: handoff,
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
        finishState = { kind: 'refused', answer: outcome, why: reasonOf(why) };
        return;
      }
      // The error frame can land before the dispatch's promise resolves: a
      // refusal drawn while it was in flight is the page's answer, not a
      // confirmation the return path overwrites.
      if (answerRefused()) return;
    }
    filedReview = null;
    returnTo(outcome, filed.number, 1200);
  }

  /**
   * File and leave without answering: the one verb a deep link has.
   *
   * **The door opens even when the document never did.** A refused read
   * has no path and no drafts, so there is nothing to file - but the
   * reader is still owed the way back.
   */
  async function done(): Promise<void> {
    finishState = { kind: 'sending', answer: 'done' };
    const filed = await fileDrafts('done');
    if (filed === null) return;
    filedReview = null;
    returnTo('done', filed.number, 1200);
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
    setTimeout(() => {
      if (left) return;
      // A refusal that arrived during the beat overrides the confirmation:
      // the page stays and draws it rather than leaving as though the call
      // had landed.
      if (answerRefused()) return;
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
    }}
    onpress={() => (pressedEdit = true)}
    onhold={() => (pressedEdit = true)}
    field={(el: HTMLElement | null) => {
      editField = el;
      el?.focus();
    }}
  />
{/snippet}

{#snippet htmlCard(card: HtmlCard)}
  {#if card.kind === 'thread'}
    {@const spot = card.placement}
    {@const thread = spot.thread}
    {#if statusName(thread.status) === 'resolved' && !opened.has(thread.id)}
      <div
        class="doc-html-resolved"
        class:is-active={activeOrdinal === card.ordinal}
        data-ordinal={card.ordinal}
      >
        <ResolvedMarker
          first={thread.comments[0]?.text ?? ''}
          where={targetLabel(card.ordinal)}
          onopen={() => opened.add(thread.id)}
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
        class:is-active={activeOrdinal === card.ordinal}
        role="group"
        tabindex="0"
        aria-label={`Show ${targetLabel(card.ordinal)} on the page`}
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
              <button class="rv-a" type="button" onclick={() => opened.delete(thread.id)}
                >collapse</button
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
      class:is-active={activeOrdinal === card.ordinal}
      role="group"
      tabindex="0"
      aria-label={`Show ${targetLabel(card.ordinal)} on the page`}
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

<main class="wrap doc-page" class:wide={held.kind === 'pdf'}>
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
          {#if htmlResult.stripped}
            <p class="doc-html-notice">
              viewed as a static document; {htmlResult.reasons.join(', ')}
            </p>
          {/if}
          <div class="doc-html-host" bind:this={htmlHost}></div>
        </article>
      {:else}
        <article class="doc-body doc-html-body" bind:this={bodyEl}>
          {#if htmlResult.stripped}
            <p class="doc-html-notice">
              viewed as a static document; {htmlResult.reasons.join(', ')}
            </p>
          {/if}
          <div class="doc-html-layout" class:no-rail={htmlCards.length === 0}>
            <div class="doc-html-main">
              <div class="doc-html-host" bind:this={htmlHost}></div>
              {#if composing !== null && composingHtml !== null}
                <div class="doc-compose doc-html-compose">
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
                        aria={{ label: `comment on ${composingHtml.label}` }}
                        bind:value={commentText}
                        onkeydown={(event: KeyboardEvent) => {
                          if (event.key !== 'Enter' || event.shiftKey) return;
                          event.preventDefault();
                          if (commentText.trim() !== '') writeHtmlComment();
                        }}
                        field={(el: HTMLElement | null) => {
                          field = el;
                          el?.focus();
                        }}
                      />
                    {/if}
                  </div>
                  <div class="doc-compose-acts">
                    <button
                      class="doc-comment-btn"
                      disabled={commentText.trim() === ''}
                      onclick={() => writeHtmlComment()}>comment</button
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
                  {#if blockLine !== null}
                    <div class="doc-dictateline {blockLine.tone}">{blockLine.text}</div>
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
                        field?.focus();
                      }}
                    />
                  {/if}
                </div>
              {/if}
            </div>
            {#if htmlCards.length > 0}
              <aside class="doc-html-rail" aria-label="document comments">
                {#each htmlCards as card (card.key)}
                  {@render htmlCard(card)}
                {/each}
              </aside>
            {/if}
          </div>
          <div class="doc-html-overlay">
            {#each overlayTargets as target (target.ordinal)}
              {@const rect = overlayRects[target.ordinal]}
              <button
                class="doc-html-add"
                class:is-active={activeOrdinal === target.ordinal ||
                  hoveredOrdinal === target.ordinal}
                type="button"
                aria-label={`comment on ${target.label}`}
                style:top={rect === undefined ? null : `${rect.top}px`}
                style:left={rect === undefined ? null : markerLeft(rect)}
                onclick={() => openHtmlComposer(target)}>+</button
              >
            {/each}
            {#each htmlBadges as badge (badge.ordinal)}
              {@const rect = overlayRects[badge.ordinal]}
              <button
                class="doc-html-badge"
                class:is-active={activeOrdinal === badge.ordinal}
                type="button"
                aria-label={badge.name}
                style:top={rect === undefined ? null : `${rect.top + 28}px`}
                style:left={rect === undefined ? null : markerLeft(rect)}
                onclick={(event) => pressBadge(badge.ordinal, event.currentTarget)}
                onkeydown={(event) => {
                  if (event.repeat) return;
                  if (event.key !== 'Enter' && event.key !== ' ') return;
                  event.preventDefault();
                  pressBadge(badge.ordinal, event.currentTarget);
                }}>{badge.number}</button
              >
            {/each}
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
          </div>
          {#if unplaceable.length > 0 || unplaceableDrafts.length > 0}
            <section class="doc-stale">
              <h2>cannot be placed in this version of the document</h2>
              {#each unplaceable as spot (spot.thread.id)}
                {@const thread = spot.thread}
                <div class="doc-note doc-quoted">
                  {#if thread.anchor.context.length > 0}
                    <div class="doc-quote">
                      {#each thread.anchor.context as captured, at (at)}<div>{captured}</div>{/each}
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
        <!-- The narrow comments control and panel sit outside the document
             body: the body is a container-type query container, and a fixed
             descendant of one is positioned against the container's box
             rather than the viewport. -->
        {#if !layoutWide && htmlCommentCount > 0}
          <button
            class="doc-html-comments"
            type="button"
            onclick={(event) => openPanel(null, event.currentTarget)}
            >{htmlCommentCount} {htmlCommentCount === 1 ? 'comment' : 'comments'}</button
          >
        {/if}
        {#if panelOpen}
          <div
            class="doc-html-panel"
            role="dialog"
            aria-modal="true"
            aria-label="document comments"
            tabindex="-1"
            bind:this={panelEl}
          >
            <button class="doc-cancel-btn doc-html-panel-close" type="button" onclick={closePanel}
              >close</button
            >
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
              }}
              onpress={() => (pressedEdit = true)}
              onhold={() => (pressedEdit = true)}
              field={(el: HTMLElement | null) => {
                editField = el;
                el?.focus();
              }}
            />
          {/if}
        {/each}
        {#if composing?.row === row.line}
          <div class="doc-compose">
            <!-- **The block's box takes a take the way the composer's does**:
                 the bar takes the field's own line while a take runs, so
                 nothing is added and nothing moves as one starts or ends. -->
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
                  aria={{
                    label:
                      composing?.target === 'line'
                        ? `comment on line ${composing.line}`
                        : 'comment on this part of the document',
                  }}
                  bind:value={commentText}
                  onkeydown={(event: KeyboardEvent) => {
                    // **Enter comments**, as the button does, with the button's
                    // own guard: the same key sends in every box (the maintainer,
                    // 2026-10-15).
                    if (event.key !== 'Enter' || event.shiftKey) return;
                    event.preventDefault();
                    if (commentText.trim() !== '') writeComment(row);
                  }}
                  field={(el: HTMLElement | null) => {
                    field = el;
                    // Clicking the target opens a box that is already ready
                    // to type: the reader types and presses Enter (the maintainer,
                    // 2026-11-05).
                    el?.focus();
                  }}
                />
              {/if}
            </div>
            <div class="doc-compose-acts">
              <button
                class="doc-comment-btn"
                disabled={commentText.trim() === ''}
                onclick={() => writeComment(row)}>comment</button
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
            {#if blockLine !== null}
              <div class="doc-dictateline {blockLine.tone}">{blockLine.text}</div>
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
                  // The keyboard goes back where Escape puts it, so closing by
                  // the button is not a dead end for a keyboard reader.
                  field?.focus();
                }}
              />
            {/if}
          </div>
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

  <!-- **The door is the hand-off's answer.** A parked call is answered by
       exactly two outcomes - approve, or send feedback - both carrying the
       one feedback box, and pressing neither leaves the call parked. A deep
       link has no call to answer, so it keeps the one `done` that files the
       comments and returns. The door opens even when the document never
       did: a refused read still has an answer to give. -->
  {#if held.state !== 'reading'}
    <div class="doc-exit">
      {#if finishState.kind === 'done'}
        <p class="doc-left">
          {finishState.answer === 'approve'
            ? 'approved'
            : finishState.answer === 'feedback'
              ? 'sent back'
              : 'done'}{finishState.number === null
            ? ''
            : ` - review left (R${finishState.number})`}{handoff === null
            ? '.'
            : ' - the agent has it.'}
        </p>
      {:else}
        <!-- **One feedback box.** Its words are the answer's note, carried to
             the agent with whichever answer is chosen, and the review's own
             description when drafts exist: one box where the page used to
             draw a summary and a note side by side. -->
        {#if handoff !== null || (held.path !== null && drafts.length > 0)}
          {@const feedbackPhase = takeIn === 'feedback' ? rowPhase : null}
          <div class="doc-wordline line" class:takeline={feedbackPhase !== null}>
            {#if feedbackPhase !== null}
              <TakeCard
                take={composer.take}
                wire={rowWire}
                phase={feedbackPhase}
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
          {#if handoff !== null}
            <!-- The requirement, in words: the button stays in the tab order
                 and an empty press turns this line into the warning. -->
            <p class="doc-hint" class:warn={feedbackHint && feedbackText.trim() === ''}>
              {feedbackHint && feedbackText.trim() === ''
                ? 'write what is off before sending feedback'
                : 'approve may carry this empty; send feedback needs words'}
            </p>
          {/if}
        {/if}
        {#if handoff !== null}
          <div class="rv-finishacts">
            <button
              class="doc-answer-btn"
              type="button"
              disabled={finishState.kind === 'sending'}
              onclick={() => void answer('approve')}
              >{finishState.kind === 'sending' && finishState.answer === 'approve'
                ? 'approving...'
                : 'approve'}</button
            >
            <button
              class="doc-answer-btn"
              type="button"
              disabled={finishState.kind === 'sending'}
              onclick={() => void answer('feedback')}
              >{finishState.kind === 'sending' && finishState.answer === 'feedback'
                ? 'sending...'
                : 'send feedback'}</button
            >
            {#if dictation}
              <DictateControl
                {dictate}
                onpress={() => {
                  pressedFeedback = true;
                  pressedEdit = false;
                }}
                onhold={() => {
                  pressedFeedback = true;
                  pressedEdit = false;
                }}
              />
            {/if}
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
                  feedbackField?.focus();
                }}
              />
            {/if}
          </div>
        {:else}
          <div class="rv-finishacts">
            <button
              class="doc-finish-btn"
              disabled={finishState.kind === 'sending'}
              onclick={() => void done()}
              >done{drafts.length > 0 ? ` (${drafts.length})` : ''}</button
            >
            <!-- The mic lives with the box, not with the door: it draws only
                 when there is a box to dictate into. -->
            {#if dictation && held.path !== null && drafts.length > 0}
              <DictateControl
                {dictate}
                onpress={() => {
                  pressedFeedback = true;
                  pressedEdit = false;
                }}
                onhold={() => {
                  pressedFeedback = true;
                  pressedEdit = false;
                }}
              />
            {/if}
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
                  feedbackField?.focus();
                }}
              />
            {/if}
          </div>
        {/if}
        {#if finishState.kind === 'refused'}
          <p class="doc-said">{finishState.why}</p>
        {/if}
      {/if}
    </div>
  {/if}
</main>
