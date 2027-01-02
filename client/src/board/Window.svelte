<script lang="ts">
  import { tick } from 'svelte';
  import { flip } from 'svelte/animate';
  import { fade, fly } from 'svelte/transition';
  import { hrefForSlot } from '../routes';
  import type { SessionSlot } from '../wire/types';
  import Icon from '../components/Icon.svelte';
  import BoardField from './BoardField.svelte';
  import BoardLine from './BoardLine.svelte';
  import Picker from '../components/Picker.svelte';
  import type { BoardVoice } from './voice';
  import { DISPOSITIONS } from './view';
  import type { FlightRow, NeedCard, WindowView } from './window';
  import { clockOf } from './window';

  /**
   * The window: the board drawn for a person, what needs them first.
   *
   * Five regions in the order a reader needs them - what needs them, what is
   * moving, what is stuck, what is next, and the backlog folded below. Every
   * fact is the server's own: this component orders and words, it never
   * derives. A row's front carries only what a person acts on; the why, the
   * links and the evidence are the row's page's, one press away.
   *
   * Everything the reader presses goes out through `onact`, the page's own
   * dispatch, and a row's id opens the drawer through `onopen`. The discuss
   * door is the exception: it is handed out through `ondiscuss` because it
   * targets another seat's prompt queue and reports its own refusal on the
   * card it was pressed on, not through `onact`.
   */
  let {
    view,
    onact = null,
    onopen = null,
    ondiscuss = null,
    discussRefusal = null,
    voice = null,
    snoozeChoice,
  }: {
    view: WindowView;
    onact?: ((command: Record<string, Record<string, unknown>>) => boolean | void) | null;
    onopen?: ((id: string, trigger: HTMLElement | null) => void) | null;
    /** The discuss door: notify the owner seat about this row and open it. */
    ondiscuss?: ((card: NeedCard, event: MouseEvent) => void) | null;
    /** The discuss door's refusal, for the card whose press met it. */
    discussRefusal?: { id: string; message: string } | null;
    /** The page's own take, for the card's word boxes; `null` without one. */
    voice?: BoardVoice | null;
    /** The deferral the person chose in this page, per ask, held on the page
     *  so a view toggle keeps it. */
    snoozeChoice: Record<string, { until: string; confirmed: boolean }>;
  } = $props();

  /** The note a decision card sends with its choice, per row. */
  const notes: Record<string, string> = $state({});
  /** The words a look's send-back carries, per row. */
  const words: Record<string, string> = $state({});
  /** Whether a card's note box is open: a card reads as an ask, not a form. */
  const noteOpen: Record<string, boolean> = $state({});
  /** Whether a card's evidence is expanded: one line until asked. */
  const evidenceOpen: Record<string, boolean> = $state({});
  /** Whether the backlog fold is open. Folded, its groups still count it. */
  let backlogOpen = $state(false);
  /** Whether a card's evidence line is actually clipped at its width: the
   *  expander is drawn only when there is something more to show. */
  const clipped: Record<string, boolean> = $state({});

  /** The two deferrals the snooze control offers, one sheet, one press each. */
  const SNOOZE_OPTIONS = [
    { value: '1h', label: '1h' },
    { value: 'activity', label: 'until it moves' },
  ];

  /** The move's own duration: a reader who asked for less gets none. */
  function motion(): number {
    return window.matchMedia('(prefers-reduced-motion: reduce)').matches ? 0 : 180;
  }

  /** The value a card's door returns: the kind decides which one. */
  function answer(
    card: NeedCard,
    value: { choice?: string; text?: string; disposition?: string },
  ): void {
    const command: Record<string, unknown> = { project: view.project, id: card.id, ...value };
    // A teaching's answer IS the lesson: the policy note its class is
    // settled by.
    if (card.kind === 'teaching') command['lesson'] = value.text ?? '';
    // A note rides beside a pressed option or disposition. Where the box IS
    // the answer (a clarification's words, a teaching's lesson), sending it
    // again as a note would say the same thing twice.
    if (value.text === undefined) {
      const note = notes[card.id]?.trim();
      if (note !== undefined && note !== '') command['words'] = note;
    }
    act({ task_answer: command });
  }

  /** The person marked an ask seen: theirs to press, never an agent's. */
  function acknowledge(card: NeedCard): void {
    act({ task_ack: { project: view.project, id: card.id } });
  }

  /** The person deferred an ask until a time, or until the row moves. A
   *  dispatch the socket refuses records nothing: the trigger must not name a
   *  deferral the transport never carried. */
  function snooze(card: NeedCard, until: string): void {
    if (!act({ task_snooze: { project: view.project, id: card.id, until } })) return;
    snoozeChoice[card.id] = { until, confirmed: card.snoozed };
  }

  /** What the snooze trigger reads: not deferred, the option just chosen
   *  (once the card is snoozed), or the state word a reloaded card carries. */
  function snoozeShown(card: NeedCard): string {
    if (!card.snoozed) return 'snooze';
    const chosen = snoozeChoice[card.id]?.until;
    if (chosen === undefined) return 'snoozed';
    return SNOOZE_OPTIONS.find((option) => option.value === chosen)?.label ?? 'snoozed';
  }

  /** What the picker holds: while the card is not snoozed it holds no value;
   *  while snoozed it is the choice this page made - which matches its option
   *  and opens on that row - or the state word a reloaded card carries,
   *  which matches no option so the sheet opens on its first row. */
  function snoozeValue(card: NeedCard): string | null {
    return card.snoozed ? (snoozeChoice[card.id]?.until ?? 'snoozed') : null;
  }

  /**
   * The all-clear's whole sentence: a claim, and the evidence behind it.
   * One interpolation, so the sentence reads as one line however the markup
   * wraps.
   *
   * **A check the server never stamped is not evidence.** `checkedAt` is null
   * on a payload older than the field (and on a malformed one); a clock read
   * here would claim a check that did not happen, and it would advance with
   * the page's own tick. So the null case draws the plain claim, exactly as a
   * payload with no attention block does.
   */
  function claimLine(view: WindowView): string {
    const attention = view.attention;
    if (attention === null || attention.checkedAt === null) return 'nothing is waiting on you';
    return `nothing needs you - checked ${clockOf(attention.checkedAt)}`;
  }

  /** Measure whether an evidence line is clipped, re-checked on resize and
   *  whenever the line's words change: a character count cannot know the
   *  card's width, and a control that re-renders the same string is worse
   *  than none. The text rides the parameter so a live rewrite re-measures. */
  function measureEvidence(
    node: HTMLElement,
    params: [id: string, text: string],
  ): {
    update: () => void;
    destroy: () => void;
  } {
    const [id] = params;
    const check = (): void => {
      clipped[id] = node.scrollWidth > node.clientWidth + 1;
    };
    // A new param means the words changed; measure after the text lands,
    // not against the previous string Svelte has not replaced yet.
    const remeasure = (): void => {
      void tick().then(check);
    };
    check();
    // One observer per line measures content and box together; the window
    // listener is the fallback where ResizeObserver is absent.
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(check);
    observer?.observe(node);
    if (observer === null) window.addEventListener('resize', check);
    return {
      update: remeasure,
      destroy(): void {
        observer?.disconnect();
        if (observer === null) window.removeEventListener('resize', check);
        clipped[id] = false;
      },
    };
  }

  function act(command: Record<string, Record<string, unknown>>): boolean {
    return onact?.(command) !== false;
  }

  /** Bring a refusal line into view when it appears: the press may sit at
   *  the viewport's edge. */
  function reveal(node: HTMLElement): void {
    if (typeof node.scrollIntoView === 'function') node.scrollIntoView({ block: 'nearest' });
  }

  /** The seat's page, where the discuss door opens the owner seat. */
  function discussHref(seat: SessionSlot): string {
    return hrefForSlot(seat);
  }

  /** The owner cell a flight line draws: `unclaimed` when no seat holds it,
   *  and `gone` when the label has no live session behind it. */
  function whoOf(line: FlightRow): { label: string; live: boolean; href: string | null } {
    if (line.owner === null) return { label: 'unclaimed', live: true, href: null };
    return {
      label: line.owner,
      live: line.ownerLive,
      href: line.ownerLive && line.seat !== null ? hrefForSlot(line.seat) : null,
    };
  }

  /** The chip an evidence state draws; `null` for a row carrying none. */
  function evidenceChip(state: 'verified' | 'unchecked' | 'failed' | null): {
    label: string;
    tone: string;
  } | null {
    if (state === 'verified') return { label: 'evidence verified', tone: 'blue' };
    if (state === 'failed') return { label: 'evidence refused', tone: 'bad' };
    if (state === 'unchecked') return { label: 'evidence unchecked', tone: 'warn' };
    return null;
  }
</script>

<section class="w-window" aria-label="the board window">
  <section class="w-part" aria-labelledby="w-needs-h">
    <h2 id="w-needs-h" class="w-h">
      NEEDS YOU {#if view.needs.length > 0}<span class="w-n">{view.needs.length}</span>{/if}
    </h2>
    {#if view.needs.length === 0}
      <!-- **The empty state is a claim with its evidence**, not an absence:
           when it was checked. -->
      {#if view.attention !== null}
        <p class="w-claim">{claimLine(view)}</p>
      {:else}
        <p class="w-quiet">nothing is waiting on you</p>
      {/if}
    {:else}
      <div class="w-needs">
        {#each view.needs as card (card.id)}
          {@const chip = evidenceChip(card.evidenceState)}
          {@const expanded = evidenceOpen[card.id] === true}
          {@const note = noteOpen[card.id] === true}
          <article
            class="w-need"
            class:snoozed={card.snoozed}
            class:seen={card.acknowledged}
            data-id={card.id}
            animate:flip={{ duration: motion() }}
            in:fly={{ y: 8, duration: motion() }}
            out:fade={{ duration: motion() }}
          >
            <div class="w-meta">
              <span class="w-kind"
                >{#if card.kind === 'look'}<Icon name="check" /> a look{:else}{card.kind}{/if}</span
              >
              <span class="w-ctx"
                >{card.subject}{#if card.owner !== null}{' \u{b7} '}{card.owner}{/if}</span
              >
              {#if card.class !== null}<span class="w-chip" title="the class a teaching settles"
                  >{card.class}</span
                >{/if}
              {#if card.acknowledged}
                <span
                  class="w-chip"
                  class:warn={card.forgotten}
                  title={card.forgotten
                    ? "acknowledged and still unanswered past the drive's reminder"
                    : null}>{card.forgotten ? 'seen, forgotten' : 'seen'}</span
                >
              {/if}
              {#if card.snoozed}<span class="w-chip">snoozed</span>{/if}
              {#if card.dueAt !== null}
                <span class="w-chip" title="the default that runs if it is ignored"
                  >{card.dueDefault ?? 'due'} at {clockOf(card.dueAt)}</span
                >
              {/if}
              <span class="w-age">waiting {card.age}</span>
            </div>
            <h3 class="w-q">{card.question}</h3>
            {#if card.artifact !== null}
              <a class="w-door" href={card.artifact.href} target="_blank" rel="noreferrer"
                >look at <span class="nm">{card.artifact.label}</span></a
              >
            {/if}
            {#if chip !== null || card.vouched !== null || card.evidence !== null}
              {@const line = card.vouched ?? card.evidence}
              {@const folded = card.vouched === null ? null : card.evidence}
              <div class="w-ev" class:open={expanded}>
                {#if chip !== null}<span class="b-chip {chip.tone}">{chip.label}</span>{/if}
                <!-- `orchestrator-verified:` is chrome, drawn only when the
                     row's own field carries the orchestrator's words; an
                     excerpt can never compose it. -->
                {#if card.vouched !== null}
                  <span class="w-ev-marker">orchestrator-verified:</span>
                {/if}
                {#if line !== null}
                  <!-- The whole line is drawn and the CSS clips it; the
                       action measures whether it is actually clipped, so
                       `more` appears only when it has something to show
                       (or an excerpt is folded behind it). The full line
                       always rides the title. -->
                  <span class="w-ev-text" title={line} use:measureEvidence={[card.id, line]}
                    >{line}</span
                  >
                  {#if folded !== null || clipped[card.id] === true || expanded}
                    <button
                      type="button"
                      class="w-more"
                      aria-expanded={expanded}
                      onclick={() => (evidenceOpen[card.id] = !expanded)}
                      >{expanded ? 'less' : 'more'}</button
                    >
                  {/if}
                {/if}
                <!-- The excerpt an orchestrator's quote folded away keeps its
                     own line under it, once the reader asks for the rest. -->
                {#if expanded && folded !== null}
                  <span class="w-ev-text w-ev-excerpt">{folded}</span>
                {/if}
              </div>
            {/if}
            <!-- One action bar: filled primaries, an outlined secondary, and
                 the note as a ghost button. The row's meta doors are the
                 footer's, never this bar's. -->
            <div class="w-actions">
              {#if card.kind === 'look'}
                {#if card.approveBlocked !== null}
                  <p class="w-hold">{card.approveBlocked}</p>
                {:else}
                  <button
                    type="button"
                    class="b-btn b-ok w-primary"
                    onclick={() =>
                      act({
                        task_verdict: { project: view.project, id: card.id, approve: true },
                      })}>approve</button
                  >
                {/if}
                <button
                  type="button"
                  class="b-btn b-no w-secondary"
                  onclick={() =>
                    act({
                      task_verdict: {
                        project: view.project,
                        id: card.id,
                        approve: false,
                        words: words[card.id] ?? '',
                      },
                    })}>send back</button
                >
              {:else if card.kind === 'decision'}
                {#if card.options.length > 0}
                  <div class="w-options" role="group" aria-label="answer with one of">
                    {#each card.options as option (option)}
                      <button
                        type="button"
                        class="w-primary"
                        onclick={() => answer(card, { choice: option })}>{option}</button
                      >
                    {/each}
                  </div>
                {/if}
              {:else if card.kind === 'exception'}
                <div class="w-options" role="group" aria-label="dispose of it">
                  {#each DISPOSITIONS as disposition (disposition)}
                    <button
                      type="button"
                      class="w-primary"
                      onclick={() => answer(card, { disposition })}>{disposition}</button
                    >
                  {/each}
                </div>
              {/if}
              {#if card.kind === 'clarification' || card.kind === 'teaching'}
                {#if note}
                  <BoardField
                    id="{card.id}:note"
                    value={notes[card.id] ?? ''}
                    oninput={(text: string) => (notes[card.id] = text)}
                    {voice}
                    placeholder={card.kind === 'teaching' ? 'the lesson' : 'your answer'}
                    label={card.kind === 'teaching'
                      ? 'the lesson that settles the class'
                      : 'your answer'}
                  />
                  <button
                    type="button"
                    class="w-primary"
                    onclick={() => answer(card, { text: notes[card.id] ?? '' })}
                    >{card.kind === 'teaching' ? 'settle the class' : 'answer'}</button
                  >
                {:else}
                  <button
                    type="button"
                    class="w-ghost"
                    aria-expanded={note}
                    onclick={() => (noteOpen[card.id] = true)}
                    >{card.kind === 'teaching'
                      ? 'write the lesson'
                      : 'answer in your words'}</button
                  >
                {/if}
              {:else if card.kind === 'look'}
                {#if note}
                  <BoardField
                    id="{card.id}:note"
                    value={words[card.id] ?? ''}
                    oninput={(text: string) => (words[card.id] = text)}
                    {voice}
                    placeholder="what to change"
                    label="what to change (sent back with it)"
                  />
                {:else}
                  <button
                    type="button"
                    class="w-ghost"
                    aria-expanded={note}
                    onclick={() => (noteOpen[card.id] = true)}>add a note</button
                  >
                {/if}
              {:else if card.kind === 'decision' && card.options.length === 0}
                <!-- **A decision with no enumerated options is still a
                     choice**: the words the person types ARE the choice, sent
                     as one, never as free text the core would refuse. -->
                {#if note}
                  <BoardField
                    id="{card.id}:note"
                    value={notes[card.id] ?? ''}
                    oninput={(text: string) => (notes[card.id] = text)}
                    {voice}
                    placeholder="your choice"
                    label="the choice you are naming"
                  />
                  <button
                    type="button"
                    class="w-primary"
                    disabled={(notes[card.id] ?? '').trim() === ''}
                    onclick={() => answer(card, { choice: (notes[card.id] ?? '').trim() })}
                    >answer</button
                  >
                {:else}
                  <button
                    type="button"
                    class="w-ghost"
                    aria-expanded={note}
                    onclick={() => (noteOpen[card.id] = true)}>answer in your own words</button
                  >
                {/if}
              {:else if note}
                <BoardField
                  id="{card.id}:note"
                  value={notes[card.id] ?? ''}
                  oninput={(text: string) => (notes[card.id] = text)}
                  {voice}
                  placeholder="note (optional)"
                  label="the note sent with the answer"
                />
              {:else}
                <button
                  type="button"
                  class="w-ghost"
                  aria-expanded={note}
                  onclick={() => (noteOpen[card.id] = true)}>add a note</button
                >
              {/if}
            </div>
            <!-- The person's own acts, one row of small quiet controls: each
                 is a shaped pill at the card's radius, content-sized, and the
                 row folds when the card is narrow rather than squeezing a
                 label into two lines. `mark seen` is the ghost of the pair,
                 and both it and snooze draw the state they wrote. -->
            <div class="w-foot">
              {#if card.seat !== null}
                <a
                  class="w-foot-link"
                  href={discussHref(card.seat)}
                  onclick={(event) => ondiscuss?.(card, event)}>discuss</a
                >
              {/if}
              <button
                type="button"
                class="w-foot-link"
                onclick={(event) => onopen?.(card.id, event.currentTarget)}>open the row</button
              >
              {#if card.acknowledged}
                <span class="w-foot-link w-seen"><Icon name="check" /> seen</span>
              {:else}
                <button
                  type="button"
                  class="w-foot-link w-foot-ghost"
                  onclick={() => acknowledge(card)}>mark seen</button
                >
              {/if}
              <Picker
                label="snooze this ask"
                title="snooze"
                variant="pill"
                shown={snoozeShown(card)}
                pressed={card.snoozed}
                value={snoozeValue(card)}
                options={SNOOZE_OPTIONS}
                onchange={(until: string) => snooze(card, until)}
              />
              {#if discussRefusal !== null && discussRefusal.id === card.id && card.seat !== null}
                <p class="w-hold" role="status" use:reveal>{discussRefusal.message}</p>
              {/if}
            </div>
          </article>
        {/each}
      </div>
    {/if}
  </section>

  <!-- IN FLIGHT: one line per row a seat holds - what it is, who holds it,
       how long since it moved. -->
  <section class="w-part" aria-labelledby="w-flight-h">
    <h2 id="w-flight-h" class="w-h">
      IN FLIGHT {#if view.flight.length > 0}<span class="w-n">{view.flight.length}</span>{/if}
    </h2>
    {#if view.flight.length === 0}
      <p class="w-quiet">no seat is holding work</p>
    {:else}
      <ul class="w-list w-lines">
        {#each view.flight as line (line.id)}
          <BoardLine row={line} who={whoOf(line)} right={line.age} {onopen} />
        {/each}
      </ul>
    {/if}
  </section>

  <!-- BLOCKED: the waits that are not the reader's, each named with what it
       waits on. Zero is the goal. -->
  <section class="w-part" aria-labelledby="w-blocked-h">
    <h2 id="w-blocked-h" class="w-h">
      BLOCKED {#if view.blocked.length > 0}<span class="w-n">{view.blocked.length}</span>{/if}
    </h2>
    {#if view.blocked.length === 0}
      <p class="w-quiet">nothing is blocked</p>
    {:else}
      <!-- `w-stack`: on a phone the wait drops to its own line, so the seat
           that clears it stays whole. -->
      <ul class="w-list w-lines w-stack">
        {#each view.blocked as line (line.id)}
          <BoardLine row={line} reason={line.waits} right={line.age} {onopen} />
        {/each}
      </ul>
    {/if}
  </section>

  <!-- NEXT: the ranked ready queue, right edge carrying its place. -->
  <section class="w-part" aria-labelledby="w-next-h">
    <h2 id="w-next-h" class="w-h">
      NEXT {#if view.next.length > 0}<span class="w-n">{view.next.length}</span>{/if}
    </h2>
    {#if view.next.length === 0}
      <p class="w-quiet">the queue is empty</p>
    {:else}
      <ol class="w-list w-lines">
        {#each view.next as row (row.id)}
          <BoardLine
            {row}
            reason={row.standing
              ? `standing${row.measure === null ? '' : ` \u{b7} every ${row.measure}`}`
              : row.measure}
            right="rank {row.rank}"
            {onopen}
          />
        {/each}
      </ol>
    {/if}
  </section>

  <!-- THE BACKLOG: folded, its groups count it; opened, it draws short
       titles only - the rows' dossiers stay on their pages. -->
  <section class="w-part" aria-labelledby="w-backlog-h">
    <h2 id="w-backlog-h" class="w-h">
      BACKLOG {#if view.backlog.total > 0}<span class="w-n">{view.backlog.total}</span>{/if}
    </h2>
    {#if view.backlog.total === 0}
      <p class="w-quiet">the backlog is empty</p>
    {:else}
      <button
        type="button"
        class="b-fold"
        aria-expanded={backlogOpen}
        onclick={() => (backlogOpen = !backlogOpen)}
        >{backlogOpen ? 'show less' : `show the rows (${view.backlog.total})`}</button
      >
      <div class="w-groups">
        {#each view.backlog.groups as group (group.key ?? 'no-epic')}
          <span class="w-group">{group.name} <b>{group.count}</b></span>
        {/each}
      </div>
      {#if backlogOpen}
        {#each view.backlog.groups as group (group.key ?? 'no-epic')}
          <h3 class="w-group-h">{group.name} <span class="w-n">{group.count}</span></h3>
          <ul class="w-list w-lines">
            {#each group.rows as row (row.id)}
              <BoardLine {row} right={row.age} {onopen} />
            {/each}
          </ul>
        {/each}
      {/if}
    {/if}
  </section>
</section>
