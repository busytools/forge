<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { SvelteSet } from 'svelte/reactivity';
  import { review } from './review.svelte';
  import { stripController } from './strip-controller.svelte';
  import { portal } from './strip-panel';

  /**
   * The review row in the strip above the composer: what this seat's branch
   * has under review, and the door to the page that draws it.
   *
   * **The strip is how the page is reached**, not only its URL: the row says
   * how many answers wait to be read - the live fact a reviewer is looking
   * for - and the panel lists the threads and opens the page. It draws
   * wherever the tree row draws (#2203), with no thread lines when nothing
   * is filed; a threads read that did not land draws as itself.
   */
  /** Where this seat's review lives, handed in by the page that owns the seat. */
  let { href = null }: { href?: string | null } = $props();
  /** The segment and its list, so leaving and opening can be told apart. */
  let segEl: HTMLElement | null = $state(null);
  let listEl: HTMLElement | null = $state(null);
  /** The panel's shared interaction state machine. */
  const panel = stripController({ seg: () => segEl, list: () => listEl });
  /** Whether the panel is drawn. */
  const open = $derived(panel.open);

  const waiting = $derived(review.waiting());
  const rows = $derived(review.rows());
  /** The threads the branch has: the read's own row is not one of them. */
  const count = $derived(rows.filter((row) => !row.synthetic).length);

  /** The filed rounds, oldest first - the conversation's own direction. */
  const sets = $derived(review.sets());
  /** Which threads the reader has opened, by id: the panel's own visit. */
  const opened = new SvelteSet<string>();

  function toggleThread(id: string): void {
    if (opened.has(id)) opened.delete(id);
    else opened.add(id);
  }

  /** The toggle's own words: what waits, else what is open, else the noun. */
  const label = $derived(
    waiting > 0
      ? `${waiting} to read`
      : count > 0
        ? `${count} thread${count === 1 ? '' : 's'}`
        : 'review',
  );
</script>

{#if review.anything()}
  <span class="sg-seg" class:open bind:this={segEl}>
    <button
      type="button"
      class="sg-tog"
      aria-expanded={open}
      aria-label="the reviews on this seat's branch"
      onclick={panel.toggle}
      onpointerenter={panel.enter}
      onpointerleave={panel.leave}
      onfocusin={panel.focusIn}
      onfocusout={panel.release}
      onkeydown={panel.escape}
    >
      <Icon name="review" />
      <span class:needs={waiting > 0}>{label}</span>
    </button>

    {#if open}
      <div
        class="sg-list"
        bind:this={listEl}
        style={panel.limits}
        use:portal={segEl}
        role="presentation"
        onpointerenter={panel.enter}
        onpointerleave={panel.leave}
      >
        {#if href !== null}
          <!-- The way onto the page that draws the diff, its threads and the
               writing: a door rather than a row, drawn apart from the thread
               rows so it is never taken for one of them. -->
          <a class="sg-open" {href} onclick={panel.close}>open review {'\u{2192}'}</a>
        {/if}
        {#if sets.length === 0}
          <div class="sg-head">nothing under review on this branch yet</div>
        {/if}
        {#each sets as set (set.id)}
          {@const unread = set.number === 0}
          <div class="sg-grp" role="presentation">
            <div class="sg-it">
              <span class="nm lead">{unread ? 'not read' : `R${set.number}`}</span>
              {#if set.age !== ''}<span class="n">{set.age}</span>{/if}
            </div>
            {#if set.summary !== null && set.summary !== ''}
              <div class="sg-sub">{set.summary}</div>
            {/if}
            {#if set.chips.length > 0}
              <div class="sg-chips">
                {#each set.chips as chip (chip.state)}
                  <span class="chip {chip.state}">{chip.count} {chip.state}</span>
                {/each}
              </div>
            {/if}
            {#if unread}
              <!-- A read that did not land draws as itself, its reason at
                   rest: there are no rounds to expand. -->
              <div class="sg-sub">{set.threads[0]?.turns[0]?.text ?? ''}</div>
            {:else}
              {#each set.threads as thread (thread.id)}
                <button
                  type="button"
                  class="sg-thread"
                  aria-expanded={opened.has(thread.id)}
                  onclick={() => toggleThread(thread.id)}
                  onfocusout={panel.release}
                  onkeydown={panel.escape}
                >
                  <span class="nm">{thread.where}</span>
                  <span class="n {thread.state}">{thread.state}</span>
                </button>
                {#if opened.has(thread.id)}
                  {#if thread.code.length > 0}
                    <pre class="sg-code" class:captured={!thread.inDiff}>{thread.code.join(
                        '\n',
                      )}</pre>
                  {/if}
                  {#each thread.turns as turn, i (i)}
                    <div class="sg-turn">
                      {#if turn.author !== ''}<span class="who">{turn.author}</span>{/if}
                      <div class="sg-sub">{turn.text}</div>
                    </div>
                  {/each}
                {/if}
              {/each}
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  </span>
{/if}

<style>
  .needs {
    color: var(--warn);
  }
</style>
