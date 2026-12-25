<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { tasks } from './tasks.svelte';
  import { stripController } from './strip-controller.svelte';
  import { portal } from './strip-panel';

  /**
   * The tasks row in the strip above the composer: what this seat's project
   * holds, how far along each is, and who holds it.
   *
   * **A task that moved lights its row for a beat.** The read this row serves
   * is knowing that something happened without watching the list, so a status
   * change - or a task arriving - tints the row the same way the reveal tints
   * the row it lands on, and the tint clears itself.
   */
  /**
   * Where this project's board lives, handed in by the page that owns the
   * seat. The strip is the door: the pill is the count, the list's first
   * line opens the board itself.
   */
  let { href = null }: { href?: string | null } = $props();
  /** The segment and its list, so leaving and opening can be told apart. */
  let segEl: HTMLElement | null = $state(null);
  let listEl: HTMLElement | null = $state(null);
  /** The panel's shared interaction state machine. */
  const panel = stripController({ seg: () => segEl, list: () => listEl });
  /** Whether the panel is drawn. */
  const open = $derived(panel.open);

  const count = $derived(tasks.count());
</script>

{#if tasks.anything()}
  <span class="sg-seg" class:open bind:this={segEl}>
    <button
      type="button"
      class="sg-tog"
      aria-expanded={open}
      aria-label="the tasks this project holds"
      onclick={panel.toggle}
      onpointerenter={panel.enter}
      onpointerleave={panel.leave}
      onfocusin={panel.focusIn}
      onfocusout={panel.release}
      onkeydown={panel.escape}
    >
      <Icon name="tasks" />
      {`${count.done} of ${count.total}`}
    </button>

    {#if open}
      <div class="sg-list" bind:this={listEl} style={panel.limits} use:portal={segEl}>
        {#if href !== null}
          <!-- The way into the whole board, in the strip the composer
               carries. A door rather than a row: it is drawn apart from the
               task rows so it is never taken for one of them. -->
          <a class="sg-open" {href} onclick={panel.close}>open board {'\u{2192}'}</a>
        {/if}
        {#each tasks.rows() as row (row.id)}
          <div
            class="sg-grp"
            role="presentation"
            onpointerenter={panel.enter}
            onpointerleave={panel.leave}
          >
            <button
              type="button"
              class="sg-it"
              class:settled={row.status === 'completed'}
              class:hit={tasks.lit(row.id)}
              title={row.owner === null ? row.meta : `${row.owner} \u{b7} ${row.meta}`}
              onclick={() => {
                // No destination behind a task yet: the row closes the list
                // and that is the whole of it.
                panel.close();
              }}
              onpointerenter={panel.enter}
              onpointerleave={panel.leave}
              onfocusout={panel.release}
              onkeydown={panel.escape}
            >
              {#if row.status === 'in_progress'}
                <span class="ring"></span>
              {:else if row.status === 'waiting'}
                <span class="wait"></span>
              {:else if row.status === 'failed'}
                <Icon name="x" class="bad" />
              {:else if row.status === 'canceled'}
                <Icon name="x" class="off" />
              {:else if row.status === 'completed'}
                <Icon name="check" class="ok" />
              {:else}
                <span class="hollow"></span>
              {/if}
              <span class="nm lead">{row.display}</span>
              {#if row.owner !== null}
                <span class="n">{row.owner}</span>
              {/if}
            </button>
            <div class="sg-sub">{row.meta}</div>
          </div>
        {/each}
      </div>
    {/if}
  </span>
{/if}
