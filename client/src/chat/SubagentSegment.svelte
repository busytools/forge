<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { askReveal } from '../session/scroll-ask';
  import { duration, tokens } from './numbers';
  import { subagents, transcribable } from './subagents.svelte';
  import { stripController } from './strip-controller.svelte';
  import { portal } from './strip-panel';
  import { firstLine } from './text';

  /**
   * The agents row in the strip above the composer: how many instances the
   * seat has out and how many it has finished, and the way into each one.
   *
   * **It rides the strip, so its lifetime is the strip's** - a turn being
   * written, plus the beat after it settles. Whether the row should outlive
   * the turn (a backgrounded instance can) is an open design call, not
   * something this component decides.
   *
   * It reads the same card join every dispatch row reads, so the counts, the
   * list and the rows can never disagree.
   *
   * **Only instances a transcript can be opened for are listed.** The row a
   * dispatch drew is where its transcript lives - and an instance that ran
   * before a restart or resume has no frames on the page, so its row would
   * open onto a brief and nothing. Such instances stay out of the list rather
   * than leading somewhere empty.
   */
  const MAX_ACTIVITY = 64;

  /** The segment and its list, so leaving and opening can be told apart. */
  let segEl: HTMLElement | null = $state(null);
  let listEl: HTMLElement | null = $state(null);
  /** The panel's shared interaction state machine. */
  const panel = stripController({ seg: () => segEl, list: () => listEl });
  /** Whether the panel is drawn. */
  const open = $derived(panel.open);

  // The COUNTS are the session's: every instance the record holds, so a
  // settled one the page cannot open still counts rather than the whole row
  // vanishing while the chat draws its dispatch. The LIST leads only where it
  // can - running instances (their row is in the live turn) and dispatches
  // the loaded conversation actually holds.
  const all = $derived(subagents.all());
  const running = $derived(all.filter((card) => card.running));
  const finished = $derived(all.length - running.length);
  const listed = $derived(transcribable(all, (id) => subagents.reachable(id)));

  /** What one instance is doing, short enough for a row: one line, capped. */
  const doing = (card: (typeof all)[number]) => {
    const said = firstLine(card.tail[card.tail.length - 1]?.title ?? 'working').trim();
    return said.length > MAX_ACTIVITY ? `${said.slice(0, MAX_ACTIVITY).trimEnd()}\u{2026}` : said;
  };

  /**
   * The list opens at its foot: the instances read oldest first, the way the
   * chat reads, so the one just started is the newest and the one a reader
   * came for. A new instance landing while the list is open is followed only
   * when the reader is already at the foot.
   */
  let seated = false;
  /** The list's height as of the previous run, so a follow judges the foot it saw. */
  let seen = 0;

  /** Put the list's scroll at its foot. */
  function toFoot(el: HTMLElement): void {
    el.scrollTop = el.scrollHeight;
  }

  /** The list's full height, read through a helper for the compiled scope. */
  function heightOf(el: HTMLElement): number {
    return el.scrollHeight;
  }

  /** Whether the foot the reader last saw is still on screen. */
  function atSeenFoot(el: HTMLElement, seen: number): boolean {
    return el.scrollTop + el.clientHeight >= seen - 48;
  }

  $effect(() => {
    const el = listEl;
    void listed.length;
    if (!open || el === null) {
      seated = false;
      return;
    }
    if (!seated) {
      seated = true;
      toFoot(el);
      seen = heightOf(el);
      return;
    }
    // Judged against the height BEFORE this run's rows landed: measured after,
    // the new content has already pushed the foot away and a batch of two or
    // more never follows.
    if (atSeenFoot(el, seen)) toFoot(el);
    seen = heightOf(el);
  });
</script>

{#if all.length > 0}
  <!-- The listeners live on the buttons themselves: the wrapper is a plain
       span, and a span wearing mouse or key handlers is a non-interactive
       element pretending to be a control. The guards in `release` are what
       keep the list open while the pointer or the keyboard is still on it. -->
  <span class="sg-seg" class:open bind:this={segEl}>
    <button
      type="button"
      class="sg-tog"
      aria-expanded={open}
      onclick={panel.toggle}
      onpointerenter={panel.enter}
      onpointerleave={panel.leave}
      onfocusin={panel.focusIn}
      onfocusout={panel.release}
      onkeydown={panel.escape}
    >
      <!-- The subagents glyph leads, so the segment reads as what it is; the
           mark after it is the state. -->
      <Icon name="subagents" />
      {#if running.length > 0}
        <span class="ring"></span>
      {:else}
        <Icon name="check" class="ok" />
      {/if}
      {running.length} running &#183; {finished} finished
    </button>

    {#if open}
      <div class="sg-list" bind:this={listEl} style={panel.limits} use:portal={segEl}>
        {#each listed as card (card.dispatch_id)}
          <button
            type="button"
            class="sg-it"
            onclick={() => {
              askReveal(card.dispatch_id);
              panel.close();
            }}
            onpointerenter={panel.enter}
            onpointerleave={panel.leave}
            onfocusout={panel.release}
            onkeydown={panel.escape}
          >
            {#if card.running}
              <span class="ring"></span>
            {:else if card.failed}
              <Icon name="x" class="bad" />
            {:else}
              <Icon name="check" class="ok" />
            {/if}
            <span class="nm">{card.agent_type ?? 'agent'}</span>
            <span class="tx">{card.running ? doing(card) : card.name}</span>
            {#if card.usage !== null}
              {#if card.usage.tool_uses > 0}
                <span class="n">
                  {card.usage.tool_uses}
                  {card.usage.tool_uses === 1 ? 'tool' : 'tools'}
                </span>
              {/if}
              <span class="n">{tokens(card.usage.total_tokens)} tokens</span>
              <span class="n">{duration(card.usage.duration_ms)}</span>
            {/if}
          </button>
        {/each}
      </div>
    {/if}
  </span>
{/if}
