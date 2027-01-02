<script lang="ts">
  import { untrack } from 'svelte';
  import { fade } from 'svelte/transition';

  import { subjectKey } from '../protocol';
  import { CONNECTION_DOWN } from '../refusals';
  import type { Connection } from '../socket';
  import type { QueueEnding, QueuedPromptRow } from '../session/wire';
  import { mintPromptId } from '../wire/ids';
  import type { SessionSlot } from '../wire/types';
  import { runningAt } from './conversation';
  import { echoes } from './echoes.svelte';
  import { wantsMotion } from './glide';
  import { appear, drawnAt } from './motion';
  import { pileExtent } from './pile-extent.svelte';
  import { renderInlineProse } from './prose';
  import {
    drawnRows,
    endingLine,
    endingRows,
    faceAt,
    noWordYet,
    retryable,
    walk,
    type DrawnRow,
  } from './queue';
  import { firstLine, joinedLine, withoutMarks } from './text';
  import { inbound } from './units';

  /**
   * The prompts waiting in the CLI's queue, drawn as a stack above the box.
   *
   * **The pile is the core's, not this view's.** The seat read carries it and
   * `prompt_queued` / `prompt_lifecycle` keep it current, so two clients agree
   * about what is waiting; this draws it and dispatches a cancel. A row leaves
   * when the core says it left - `sent`, with its own row now in the chat, or
   * `not_sent`, with this pile's ending line carrying the reason - so a prompt
   * the CLI already took cannot be drawn as dropped.
   *
   * **This client's own press joins that pile.** A send the core has not
   * answered is a `sending` card here and nowhere else, so the words have one
   * home from the keypress to the chat row.
   *
   * **One mechanism makes the depth.** Every row is absolutely positioned at
   * the pile's foot and lifted by one step per queued prompt, so the rows
   * behind the face show as edges rather than as a list: the stack inside is
   * the face plus those steps, the pile box is capped at half the conversation
   * box with its body (`.qbody`) scrolling faces and ending lines, and the
   * conversation viewport shrinks by the pile's height plus its 8px bottom
   * margin. The face is whichever row the walk is on - the
   * newest when the walk is in the box - and only the face draws its words.
   * **The step is wide on purpose** (the maintainer, 2026-10-04): at six pixels the
   * edges read as one smudge, so every queued prompt shows a strip of its own
   * card.
   */
  let {
    rows,
    ended = null,
    slot,
    connection,
  }: {
    rows: QueuedPromptRow[];
    ended?: QueueEnding | null;
    slot: SessionSlot;
    connection: Connection;
  } = $props();

  /** The seat this pile belongs to, keyed the way every pending send is. */
  const seat = $derived(subjectKey({ session: slot }));

  /**
   * This client's own sends, which the pile draws with the core's.
   *
   * **The press lives here until the core answers it.** A send the core has
   * not listed yet is a `sending` card; one that never went is an ending line
   * with the reason and the retry the reader came back for.
   */
  const pending = $derived(echoes.of(seat));
  const drawn = $derived(drawnRows(rows, pending));
  const refused = $derived(endingRows(rows, pending));

  /** The one line the record's ending leaves, where the last card was. */
  const line = $derived(endingLine(ended, endingWords));

  /**
   * The clock the 30 s bound reads.
   *
   * Ticking only while a sending card is waiting: a pile of the core's own
   * rows has no bound to report, and a page idling on one should not hold a
   * timer open for it.
   */
  let now = $state(Date.now());
  $effect(() => {
    if (!drawn.some((row) => row.state === 'sending')) return;
    const beat = setInterval(() => (now = Date.now()), 1000);
    return () => clearInterval(beat);
  });

  /**
   * The words an ending carries, as plain text.
   *
   * **A peer envelope draws its body alone**, the same rule the card uses -
   * the `[Message id=...]` head is plumbing - and the line is rendered as
   * text rather than markup, so it takes the body's prose unrendered. The
   * marks come off after the join: `joinedLine` wraps a fence in a code span
   * for an inline surface, and drawn as text those backticks are the only
   * thing the reader would see of it.
   */
  function endingWords(text: string): string {
    const envelope = inbound(text, null);
    return withoutMarks(
      joinedLine(envelope?.kind === 'peer' ? firstLine(envelope.card.body) : text),
    );
  }

  /** The step between one arc and the next. */
  const STEP = 16;

  /**
   * One row's drawn height, which the container's own height is built from.
   *
   * A constant rather than a measurement, because the app ships ONE type
   * scale (`web.css`): the row is 8+7 of padding, a 1.5-line of prose, 5 of
   * gap, a 1.5-line of mono meta and a hairline, and every row is the same by
   * construction - the words never wrap. Measuring would tie the pile to a
   * `ResizeObserver` for a number the theme already fixes.
   *
   * **The stack's own arithmetic has no cap**: it draws the whole stack and
   * the capped `.pile` box hides overflow while its body (`.qbody`) scrolls
   * the card list and any ending lines instead, so a deep queue keeps every
   * waiting prompt and ending line reachable while the face card - or the
   * newest ending line when an ending arrives - stays visible at the body's
   * foot when the room can hold it. The other edge of the same coin is the idle send:
   * `queued` and `sent` land inside one beat (measured 1-5 ms), so its card is
   * up for about a frame and the eye mostly meets the chat row the drain
   * draws.
   */
  const FACE_HEIGHT = 64;

  /** The row being walked, by uuid: null is the box. */
  let cursor = $state<string | null>(null);

  /** The pile body's scroller, whichever branch draws it: the cards and any
   * ending lines scroll together inside the capped box. */
  let pile = $state<HTMLElement | null>(null);
  /** The card listbox inside the pile body, which owns the walk's focus and
   * keys; a click on a card lands focus here. */
  let queueList = $state<HTMLElement | null>(null);
  /** The pile's root element, whichever branch draws it, measured for the follow lift. */
  let pileRoot = $state<HTMLElement | null>(null);

  /**
   * The pile's rendered height, published per seat so the conversation's
   * follow circle can clear it. A pile that leaves the DOM - either branch
   * ending, or this component unmounting - clears the seat's extent.
   */
  $effect(() => {
    const el = pileRoot;
    const key = seat;
    if (el === null) {
      pileExtent.clear(key);
      return;
    }
    const read = (): void => {
      pileExtent.set(key, el.getBoundingClientRect().height);
    };
    read();
    if (typeof ResizeObserver === 'undefined') {
      return () => pileExtent.clear(key);
    }
    const observer = new ResizeObserver(read);
    observer.observe(el);
    return () => {
      observer.disconnect();
      pileExtent.clear(key);
    };
  });

  /**
   * Every card's position on the pass just drawn.
   *
   * **Read while the card is there**, because the chat row it becomes is
   * updated by another store in the same paint: a position recorded on the way
   * out could run after the row has already mounted. A card that stays put is
   * re-measured each pass, so its leaving pass has the position from the one
   * before.
   */
  $effect(() => {
    for (const row of drawn) {
      const node = pile?.querySelector<HTMLElement>(`[id="${row.uuid}"]`);
      if (node !== null && node !== undefined) drawnAt(row.uuid, node.getBoundingClientRect());
    }
  });

  /**
   * The walk's own row, which is none once it has left.
   *
   * Derived rather than written back: the core can settle the pointed row -
   * delivered or dropped - and a cursor naming it draws nothing, so the
   * highlight and the walk's next step both read the row that still exists.
   */
  const active = $derived(
    cursor !== null && drawn.some((row) => row.uuid === cursor) ? cursor : null,
  );

  /** Where the face sits: the cursor's row, or the newest when the walk is in the box. */
  const face = $derived(faceAt(active, drawn));
  /** The face row's identity, a primitive derived so a stack-length change
   * that leaves the face row alone does not re-run the parking effect (the
   * effect still re-runs when the walked active row changes, which entering
   * the walk on the newest row relies on). */
  const faceRow = $derived(drawn[face]?.uuid ?? null);

  /** The ending region inside the pile body, so the face park can stop the
   * scroll at the card stack's foot without hiding the face card. */
  let endsEl = $state<HTMLElement | null>(null);
  /** Whether any cards are drawn; the ending-only pile has none and parks at
   * its foot instead of at a card stack. */
  const hasCards = $derived(drawn.length > 0);

  /** Whether the reader scrolled away from both park positions (the foot and
   * the face foot): scroll events recompute it and the park helpers reset it,
   * so resize re-parks and ending-arrival parks never yank a reader who
   * scrolled up. */
  let scrolledAway = false;
  /** The position the body was last parked at: the foot (newest card or
   * ending line) or the face foot (card stack bottom above ending lines). A
   * body resize re-parks the same way while the reader has not scrolled
   * away. */
  let parkMode: 'foot' | 'face' = 'foot';
  /** The body and content heights last seen at a park or scroll, so a
   * browser clamp during a layout change is not mistaken for the reader
   * scrolling to the foot. */
  let knownBody = 0;
  let knownContent = 0;

  const noteLayout = (el: HTMLElement): void => {
    knownBody = bodyHeight(el);
    knownContent = contentHeight(el);
  };

  /** The ending region's height, read untracked: mounting `.qends` when the
   * first ending arrives must not re-run the face park. Fractional layout
   * height when the element has layout, the rounded offsetHeight when it
   * does not (jsdom, where it is stubbed). */
  const endingHeight = (): number =>
    untrack(() => {
      const node = endsEl;
      if (node === null) return 0;
      const height = node.getBoundingClientRect().height;
      return height > 0 ? height : node.offsetHeight;
    });

  /** The pile body's scrolled content height: the card list plus any ending
   * lines at their fractional layout heights, or scrollHeight where there is
   * no layout to measure (jsdom). Read untracked so DOM reads inside the
   * parking effect add no reactive dependencies. */
  const contentHeight = (el: HTMLElement): number =>
    untrack(() => {
      const cards = queueList?.getBoundingClientRect().height ?? 0;
      const ends = endsEl?.getBoundingClientRect().height ?? 0;
      if (cards > 0 || ends > 0) return cards + ends;
      return el.scrollHeight;
    });

  /** The pile body's visible height: fractional layout height with a
   * fallback to clientHeight where there is no layout (jsdom). */
  const bodyHeight = (el: HTMLElement): number =>
    untrack(() => {
      const height = el.getBoundingClientRect().height;
      return height > 0 ? height : el.clientHeight;
    });

  /** Browsers quantize `scrollTop` to whole pixels (WebKit floors, Chromium
   * rounds), so a fractional target would land below the content's bottom
   * edge and clip a border; ceilings keep the edge inside the scrollport. */
  const footTarget = (el: HTMLElement): number =>
    Math.max(0, Math.ceil(contentHeight(el) - bodyHeight(el)));
  const faceTarget = (el: HTMLElement): number =>
    Math.max(0, Math.ceil(contentHeight(el) - endingHeight() - bodyHeight(el)));

  /** Park the pile body at its foot: the newest card, or the newest ending
   * line below the cards. */
  const parkFoot = (el: HTMLElement): void => {
    el.scrollTop = footTarget(el);
    noteLayout(el);
    parkMode = 'foot';
    scrolledAway = false;
  };

  /** Park the pile body so the card stack's foot sits at the bottom of the
   * viewport: the face card's bottom, above any ending lines below the
   * stack. With no ending region this is the foot itself. */
  const parkFace = (el: HTMLElement): void => {
    el.scrollTop = faceTarget(el);
    noteLayout(el);
    parkMode = 'face';
    scrolledAway = false;
  };

  /**
   * The pile body is parked so the face card (the newest, or the row the walk
   * is on) stays visible at the bottom of the stack while the `queued N`
   * header stays put, or the ending-only pile parks at its foot. A body
   * height change while the reader sits at a park position (an IME or window
   * resize shrinking the cap) re-parks the same way; a reader who scrolled
   * the body up keeps their place, including on a stack-length change that
   * leaves the face row alone (an arrival while walking an older row).
   */
  $effect(() => {
    const el = pile;
    if (el === null) return;
    // Every input that can change the face or its row: the face index, the
    // walk's active row (entering the walk on the newest row keeps the index),
    // the face row's identity and whether cards or only ending lines draw. The
    // stack length is not one: an arrival that does not move the face does
    // not move the stack either.
    void face;
    void active;
    void faceRow;
    void hasCards;
    const onScroll = (): void => {
      const atFoot = Math.abs(el.scrollTop - footTarget(el)) <= 2;
      // The ending-only pile has no card stack to face-park; its top is
      // scrolled away, never a face position.
      const atFace = queueList !== null && Math.abs(el.scrollTop - faceTarget(el)) <= 2;
      const body = bodyHeight(el);
      const content = contentHeight(el);
      const layoutChanged =
        Math.abs(body - knownBody) > 0.5 || Math.abs(content - knownContent) > 0.5;
      knownBody = body;
      knownContent = content;
      scrolledAway = !atFoot && !atFace;
      // A body growth clamps a face-parked scroll to the new foot before the
      // resize observer runs; that clamp is not the reader choosing the foot.
      if (layoutChanged && atFoot && parkMode === 'face') return;
      if (atFoot) parkMode = 'foot';
      else if (atFace) parkMode = 'face';
    };
    if (hasCards) parkFace(el);
    else parkFoot(el);
    el.addEventListener('scroll', onScroll, { passive: true });
    if (typeof ResizeObserver === 'undefined') {
      return () => el.removeEventListener('scroll', onScroll);
    }
    const observer = new ResizeObserver(() => {
      if (scrolledAway) return;
      if (parkMode === 'face') parkFace(el);
      else parkFoot(el);
    });
    observer.observe(el);
    return () => {
      el.removeEventListener('scroll', onScroll);
      observer.disconnect();
    };
  });

  /** How many ending lines the pile draws: refused sends plus the record's
   * own ending line. */
  const endingCount = $derived(refused.length + (line !== null ? 1 : 0));

  /**
   * A new ending line (a refused send or the queue-ended line) appends below
   * the card stack, so a reader who has not scrolled away is re-parked at the
   * body's foot to bring the ending's foot into view; a line taller than the
   * body leaves its top above the viewport, and its retry control too once
   * the overflow passes the control's height; the `.qends` focus stop reaches
   * the clipped control. A reader who scrolled the pile up keeps their place.
   */
  let endingsSeen = -1;
  $effect(() => {
    const el = pile;
    if (el === null) {
      endingsSeen = -1;
      return;
    }
    const count = endingCount;
    const first = endingsSeen < 0;
    const previous = endingsSeen;
    endingsSeen = count;
    if (count === 0) return;
    if (first || (count > previous && !scrolledAway)) parkFoot(el);
  });

  /**
   * The words the card draws, as one rendered line.
   *
   * **A peer envelope draws its body alone** (the maintainer, 2026-10-04): the raw
   * `[Message id=...]` head is plumbing, and who sent it is already the meta
   * row's own word - a different orchestrator shows its project, a thread its
   * `project/label` - so the text says nothing the row below it does not. Any
   * other prompt is the reader's own and renders the same way.
   */
  function cardWords(text: string): string {
    const envelope = inbound(text, null);
    if (envelope?.kind === 'peer') {
      return renderInlineProse(joinedLine(firstLine(envelope.card.body)));
    }
    return renderInlineProse(joinedLine(text));
  }

  /**
   * The meta's source chip: the sender for a peer envelope, the kind otherwise.
   *
   * **A peer envelope already names its sender** (`project` for an
   * orchestrator, `project/label` for a thread), and that is what tells a
   * reader what the message IS - so the chip carries it, coloured as peer
   * traffic. Every other prompt has no other sender to name, and its kind is
   * its own word.
   */
  function cardSource(row: DrawnRow): { label: string; kind: string } {
    const envelope = inbound(row.text, null);
    if (envelope?.kind === 'peer') return { label: envelope.card.peer, kind: 'peer' };
    return { label: row.source, kind: row.source };
  }

  /**
   * The card's own status: the one vocabulary, said in the row's line.
   *
   * `sending` is this client's word until the core answers; `queued` is the
   * core's; `no word yet` is the 30 s bound's uncertainty, never a failure.
   */
  function cardStatus(row: DrawnRow): string | null {
    if (row.state === 'queued') return null;
    if (noWordYet(row, now)) return 'no word yet';
    return row.state === 'sending' ? 'sending' : null;
  }

  /**
   * The walk, as the view this client replaced taught it: up enters at the
   * newest and goes older until the first queued prompt, down comes back, and
   * one more down past the newest lands in the box - focus included, so the
   * next Enter is the next send.
   */
  function move(direction: 'up' | 'down'): void {
    const was = active;
    cursor = walk(active, drawn, direction);
    if (cursor === null && was !== null && direction === 'down') {
      draft()?.focus();
    }
  }

  /**
   * Send the words again, from the line that says they did not go.
   *
   * The same dispatch the composer makes: a fresh id, a fresh pending row in
   * the pile, and the words carried exactly as they were. A refusal the first
   * attempt met is not inherited - the retry is a new send and starts its own
   * 30 s, because nothing about the first attempt's silence says this one
   * will be silent too.
   */
  function retry(words: string, source: string): void {
    if (words === '') return;
    const uuid = mintPromptId();
    echoes.remember(seat, uuid);
    const dispatch = echoes.mint();
    echoes.retireRefused(seat);
    echoes.post(seat, uuid, words, runningAt(connection, slot, false), dispatch, source);
    try {
      const crossing = connection.dispatch(
        {
          prompt_under: {
            key: slot,
            text: words,
            attachments: [],
            uuid,
            source,
            dispatch_id: dispatch,
          },
        },
        slot,
      );
      // **The crossing settles the card, exactly as the composer's send
      // does.** A reply-less dispatch answers only once the frame is on the
      // wire, and refuses it by name when the write or the link fails; a
      // retry that dropped that answer left its card on `no word yet` for
      // the page's life, with the words gone.
      void crossing.then(
        () => echoes.accept(seat, uuid, Date.now()),
        (why: unknown) =>
          echoes.refuse(seat, uuid, why instanceof Error ? why.message : String(why)),
      );
    } catch {
      // A closed socket throws rather than answering: the page's own copy is
      // the reason here.
      echoes.refuse(seat, uuid, CONNECTION_DOWN);
    }
  }

  function cancel(uuid: string): void {
    // **A send the core has not listed has nothing to cancel there.** The
    // pending card is this client's, so it is this client's to take back.
    if (!rows.some((row) => row.uuid === uuid)) {
      echoes.clear(seat, uuid);
      return;
    }
    // Fire-and-forget like the composer's send: the answer rides the stream,
    // and the row leaves when the core says it left - `cancelled: false` means
    // the CLI had already taken it, and its own `sent` frame settles it.
    void connection.dispatch({ cancel_queued_prompt: { key: slot, uuid } }, slot);
  }

  /** The box this pile hands the keyboard back to, on the page both live under. */
  function draft(): HTMLTextAreaElement | null {
    return holder?.querySelector<HTMLTextAreaElement>('textarea') ?? null;
  }

  /** Escape or ArrowDown on an ending keyboard stop hands the keyboard back to the box. */
  function onEndsKey(event: KeyboardEvent): void {
    if (event.key === 'Escape' || event.key === 'ArrowDown') {
      event.preventDefault();
      draft()?.focus();
    }
  }

  /** The composer bar, kept so the box is still reachable after the pile itself unmounts. */
  let holder: HTMLElement | null = null;
  let focused = $state(false);
  /** The node inside the pile that holds focus, so the handback fires only
   * when that node is removed and never steals focus from a control the
   * reader moved to. */
  let focusedNode: Element | null = null;

  /** Focus landing anywhere in the pile (the listbox, the ending region or a
   * retry control) records the composer bar it would hand back to and the
   * focused node. */
  function notePileFocus(node: Element | null): void {
    holder = pile?.closest('.session-page')?.querySelector<HTMLElement>('.composer') ?? null;
    focusedNode = node;
    focused = true;
  }

  function onPileFocusIn(event: FocusEvent): void {
    notePileFocus(event.target instanceof Element ? event.target : null);
  }

  /** Focus leaving the pile for another control clears the handback. A null
   * relatedTarget is ambiguous while the event fires: Chromium dispatches
   * focusout on removal before the node disconnects, while a blur to the body
   * leaves the node connected. Decide after the task settles: a node still
   * connected outside the pile was a user blur, while a removed node is
   * answered by the handback effect. */
  function onPileFocusOut(event: FocusEvent): void {
    const next = event.relatedTarget;
    if (next instanceof Node && pileRoot?.contains(next)) return;
    if (next !== null) {
      focused = false;
      focusedNode = null;
      return;
    }
    queueMicrotask(() => {
      if (
        focusedNode !== null &&
        focusedNode.isConnected &&
        !pileRoot?.contains(document.activeElement)
      ) {
        focused = false;
        focusedNode = null;
      }
    });
  }

  /**
   * Entering the pile - the empty box's up, or a click - lands on the newest,
   * which is where the walk's next up goes older from.
   */
  function onfocus(event: FocusEvent): void {
    notePileFocus(event.target instanceof Element ? event.target : null);
    if (active === null && drawn.length > 0) {
      cursor = drawn[drawn.length - 1]?.uuid ?? null;
    }
  }

  /**
   * The pile losing the focused node it held - a branch swap, the last row
   * leaving, a retry clearing its ending - hands the keyboard back to the box:
   * otherwise focus drops on the body and the next keystroke with it.
   */
  $effect(() => {
    void drawn.length;
    void endingCount;
    void pileRoot;
    if (!focused) return;
    if (
      focusedNode === null ||
      !focusedNode.isConnected ||
      pileRoot === null ||
      !pileRoot.contains(focusedNode)
    ) {
      focused = false;
      focusedNode = null;
      draft()?.focus();
    }
  });

  function onkey(event: KeyboardEvent): void {
    if (event.key === 'ArrowUp') {
      event.preventDefault();
      move('up');
      return;
    }
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      move('down');
      return;
    }
    if ((event.key === 'Backspace' || event.key === 'Delete') && active !== null) {
      event.preventDefault();
      cancel(active);
      return;
    }
    if (event.key === 'Escape') {
      // Back to the box, keyboard included: the contract the walk advertises.
      cursor = null;
      draft()?.focus();
    }
  }
</script>

{#if drawn.length > 0}
  <div class="pile" bind:this={pileRoot} onfocusin={onPileFocusIn} onfocusout={onPileFocusOut}>
    <!-- The head is OUTSIDE the listbox: a listbox holds options and nothing
         else, so the cancel control - the mouse's way to the same act as
         backspace - sits beside it rather than inside an option. -->
    <div class="qcount">
      <span>queued <b>{drawn.length}</b></span>
      <span class="qhint"
        ><b>↑↓</b> walk{#if active !== null}
          &middot; <b>⌫</b> cancel{/if}</span
      >
    </div>
    <div class="qbody" bind:this={pile}>
      <div
        class="qlist"
        bind:this={queueList}
        tabindex="-1"
        role="listbox"
        aria-label="Queued prompts"
        aria-activedescendant={active ?? ''}
        {onfocus}
        onkeydown={onkey}
        onclick={() => queueList?.focus()}
      >
        <div class="qstack" style="height: {FACE_HEIGHT + face * STEP}px">
          <!-- Keyed on the position: a uuid is unique only while the core keeps
               it so, and a duplicate arriving must draw, not throw. -->
          {#each drawn as row, at (at)}
            {@const depth = face - at}
            {@const src = cardSource(row)}
            {@const status = cardStatus(row)}
            {#if depth >= 0}
              <div
                class="qcard"
                class:back={depth > 0}
                class:cur={active === row.uuid}
                role="option"
                id={row.uuid}
                tabindex="-1"
                aria-selected={active === row.uuid}
                style="transform: translateY({-depth * STEP}px)"
                use:appear
              >
                <!-- The card's rendered line, which the module produced from
                     escaped input: the same renderer a row's preview uses. -->
                <!-- eslint-disable-next-line svelte/no-at-html-tags -->
                <span class="w">{@html cardWords(row.text)}</span>
                <span class="m">
                  <span class="src {src.kind}">{src.label}</span>
                  {#key status}
                    {#if status !== null}
                      <span class="st" transition:fade={{ duration: wantsMotion() ? 140 : 0 }}
                        >{status}</span
                      >
                    {/if}
                  {/key}
                  {#if at === 0}<span class="nx">next</span>{/if}
                  {#if active === row.uuid}<span class="pos">#{at + 1} / {drawn.length}</span>{/if}
                </span>
              </div>
            {/if}
          {/each}
        </div>
      </div>
      {#if refused.length > 0 || line !== null}
        <!-- The ending region is a keyboard stop so a clipped line or retry
             can be scrolled into view; the pile body is the scroller. -->
        <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
        <div
          class="qends"
          bind:this={endsEl}
          tabindex="0"
          role="group"
          aria-label="Refused sends and queue endings"
          onkeydown={onEndsKey}
        >
          {#each refused as ending, at (`refused-${at}`)}
            <!-- **A retry needs words to send.** A refused image-only press has
                 none, and a button whose handler returns at once reads as broken;
                 the line alone says what happened. -->
            {#if retryable(ending.source) && ending.text !== ''}
              <div class="ended">
                {endingLine(ending, endingWords)}
                <button
                  class="retry"
                  type="button"
                  onclick={() => retry(ending.text, ending.source)}
                >
                  retry
                </button>
              </div>
            {:else}
              <div class="ended">{endingLine(ending, endingWords)}</div>
            {/if}
          {/each}
          {#if line !== null}
            <div class="ended">
              {line}
              {#if ended !== null && retryable(ended.source) && ended.text !== ''}
                <button class="retry" type="button" onclick={() => retry(ended.text, ended.source)}>
                  retry
                </button>
              {/if}
            </div>
          {/if}
        </div>
      {/if}
    </div>
  </div>
{:else if line !== null || refused.length > 0}
  <!-- The queue is empty and a card left with a word: the line stands where
       the pile was, because a row that vanishes silently reads as one that was
       delivered. It rides the same in-flow pile so the conversation viewport
       shrinks as it appears and restores as it leaves. -->
  <div
    class="pile endings"
    bind:this={pileRoot}
    onfocusin={onPileFocusIn}
    onfocusout={onPileFocusOut}
  >
    <div class="qbody" bind:this={pile}>
      <!-- The ending region is a keyboard stop so a clipped line or retry
           can be scrolled into view; the pile body is the scroller. -->
      <!-- svelte-ignore a11y_no_noninteractive_tabindex, a11y_no_noninteractive_element_interactions -->
      <div
        class="qends"
        bind:this={endsEl}
        tabindex="0"
        role="group"
        aria-label="Refused sends and queue endings"
        onkeydown={onEndsKey}
      >
        {#each refused as ending, at (`refused-${at}`)}
          <!-- A retry needs words to send, here as on the drawn pile above. -->
          {#if retryable(ending.source) && ending.text !== ''}
            <div class="ended">
              {endingLine(ending, endingWords)}
              <button class="retry" type="button" onclick={() => retry(ending.text, ending.source)}>
                retry
              </button>
            </div>
          {:else}
            <div class="ended">{endingLine(ending, endingWords)}</div>
          {/if}
        {/each}
        {#if line !== null}
          <div class="ended">
            {line}
            {#if ended !== null && retryable(ended.source) && ended.text !== ''}
              <button class="retry" type="button" onclick={() => retry(ended.text, ended.source)}>
                retry
              </button>
            {/if}
          </div>
        {/if}
      </div>
    </div>
  </div>
{/if}

<style>
  /* The pile sits in flow at the foot of `.conv-body`, after the scrolling
     list: it takes its rendered height, so the conversation viewport shrinks
     as it appears and restores as it leaves. A pile taller than half the
     conversation box is capped there (`max-height: 50%` resolves against
     `.conv-body`); its body (`.qbody`, holding the card list and any ending
     lines in sequence) is the one scroller while the `queued N` header stays
     visible, so neither the cards nor the ending lines and their retry
     controls can starve each other or be clipped by the cap. Its 8px
     right margin keeps the gutter clear and its 8px bottom margin is the gap
     above the composer. It paints above the follow circle (z-index 7 over 6)
     so a deep clamped pile covers it; the composer's own stacking context
     (z-index 7) paints above both. */
  .qbody {
    overflow-y: auto;
    min-height: 0;
    flex: 0 1 auto;
  }
  .qlist {
    outline: none;
  }
  /* The ending lines (refused sends and the queue-ended line) follow the
     card stack inside the pile body, so they scroll with it under the cap. */
  .qends {
    display: flex;
    flex-direction: column;
  }
  /* The ending region is a keyboard stop; its ring draws inside the box so
     the pile body's scroll clip and the face card boundary above it cannot
     hide the ring. */
  .qends:focus-visible {
    outline-offset: -2px;
    border-radius: var(--r);
  }
  /* The pile is an in-flow flex column at the conversation box's foot; the
     50% cap bounds it against `.conv-body` and `overflow: hidden` keeps the
     rounded cards inside it while `.qbody` scrolls. The 8px bottom margin is
     the gap above the composer and the 8px right margin clears the scrollbar
     gutter. */
  .pile {
    position: relative;
    flex: 0 1 auto;
    min-height: 0;
    max-height: 50%;
    overflow: hidden;
    display: flex;
    flex-direction: column;
    z-index: 7;
    margin: 0 8px 8px 0;
  }
  /* The header and the ending line sit on the pile, so each carries its own
     opaque ground from the theme (--dim on --s2 clears AA; --s3 does not). A
     content-hugging pill rather than a full-width bar, so a short line does
     not paint a band across the column; the radius and horizontal padding
     match the cards. */
  .ended {
    width: fit-content;
    max-width: 100%;
    padding: 3px 13px;
    border-radius: var(--r);
    background: var(--s2);
    font-family: var(--mono);
    font-size: var(--fs-label);
    color: var(--dim);
    display: flex;
    align-items: baseline;
    gap: 8px;
  }
  /* The card's own state, in the meta's own face: the one vocabulary, said
     where the card already carries its sender. */
  /* The state crosses in place: a reserved width means `sending` becoming
     `no word yet` never walks the chips beside it. */
  .m .st {
    color: var(--warn);
    min-width: 11ch;
  }
  /* The refusal's retry, where the words are: a small control on the ending
     line, never a second surface. */
  .retry {
    margin-left: auto;
    padding: 0;
    border: 0;
    background: none;
    font: inherit;
    color: var(--accent);
    text-decoration: underline;
    cursor: pointer;
  }
  /* Touch reaches every control: the retry is a finger's target too, so it
     takes the 44 px minimum under a coarse pointer. */
  @media (pointer: coarse) {
    .retry {
      min-height: 44px;
    }
  }
  /* The header's pieces sit together: a right-pinned hint is a step in the
     mock's tile and a canyon in the real column (#1705). It carries the same
     opaque pill ground as the ending line. **The pill meets the card stack
     with no gap**: the margin that used to sit here was a transparent slit
     between the header and the top card. */
  .qcount {
    flex: none;
    display: flex;
    align-items: baseline;
    gap: 9px;
    width: fit-content;
    max-width: 100%;
    padding: 3px 13px;
    border-radius: var(--r);
    background: var(--s2);
    font-family: var(--mono);
    font-size: var(--fs-label);
    color: var(--dim);
    margin-bottom: 0;
  }
  .qcount b {
    color: var(--muted);
    font-weight: 400;
  }
  /* No cancel control in the head (the maintainer, 2026-10-04): its appearing and
     vanishing moved everything beside it with every step of the walk, and the
     hint below already says which key does it. */
  .qstack {
    position: relative;
  }
  .qcard {
    position: absolute;
    left: 0;
    right: 0;
    bottom: 0;
    border: 1px solid var(--line);
    border-radius: var(--r);
    background: var(--s2);
    padding: 8px 13px 7px;
  }
  /* An arc is a surface: every row behind the face keeps its words to itself,
     so nothing bleeds through the step. */
  .qcard.back .w,
  .qcard.back .m {
    visibility: hidden;
  }
  .qcard.cur {
    border-color: var(--ctl);
    background: var(--s3);
    box-shadow: 0 12px 28px rgba(0, 0, 0, 0.42);
  }
  .w {
    display: block;
    font-size: var(--fs-prose);
    color: var(--muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }
  .qcard.cur .w {
    color: var(--text);
  }
  .m {
    display: flex;
    align-items: baseline;
    gap: 8px;
    margin-top: 5px;
    font-family: var(--mono);
    font-size: var(--fs-label);
    color: var(--dim);
  }
  .m .src.you {
    color: var(--text);
  }
  .m .src.cron {
    color: var(--warn);
  }
  .m .src.gotify {
    color: var(--teal);
  }
  .m .src.slack {
    color: var(--ok);
  }
  .m .src.peer {
    color: var(--blue);
  }
  /* Forge's own deliveries, which are neither the reader's nor a connector's. */
  .m .src.forge {
    color: var(--violet);
  }
  .m .src.board {
    color: var(--muted);
  }
  .m .nx {
    color: var(--accent);
  }
  .m .pos {
    margin-left: auto;
  }
</style>
