<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { schedules } from './schedules.svelte';
  import { stripController } from './strip-controller.svelte';
  import { portal } from './strip-panel';

  /**
   * The schedules row in the strip above the composer: this seat's crons in
   * the project, when each is next due, and nothing when there are none.
   *
   * **A cron is owned by the seat that created it** (`team_role`, `None` for
   * the orchestrator), so the row keeps its own label's set, like the
   * connectors row
   * beside it. Nothing pops here: the maintainer ruled the row need only show and open,
   * so a schedule appearing or leaving simply changes the list, and the rows
   * are inert (no destination behind a schedule).
   */

  /** The segment and its list, so leaving and opening can be told apart. */
  let segEl: HTMLElement | null = $state(null);
  let listEl: HTMLElement | null = $state(null);
  /** The panel's shared interaction state machine. */
  const panel = stripController({ seg: () => segEl, list: () => listEl });
  /** Whether the panel is drawn. */
  const open = $derived(panel.open);

  const count = $derived(schedules.count());
</script>

{#if schedules.anything()}
  <span class="sg-seg" class:open bind:this={segEl}>
    <button
      type="button"
      class="sg-tog"
      aria-expanded={open}
      aria-label="the schedules this seat created"
      onclick={panel.toggle}
      onpointerenter={panel.enter}
      onpointerleave={panel.leave}
      onfocusin={panel.focusIn}
      onfocusout={panel.release}
      onkeydown={panel.escape}
    >
      <Icon name="schedules" />
      {`${count} schedule${count === 1 ? '' : 's'}`}
    </button>

    {#if open}
      <div class="sg-list" bind:this={listEl} style={panel.limits} use:portal={segEl}>
        {#each schedules.rows() as row (row.id)}
          <button
            type="button"
            class="sg-it"
            title={`${row.key} \u{b7} ${row.value}`}
            onclick={() => {
              // No destination behind a schedule: the row closes the list and
              // that is the whole of it.
              panel.close();
            }}
            onpointerenter={panel.enter}
            onpointerleave={panel.leave}
            onfocusout={panel.release}
            onkeydown={panel.escape}
          >
            <!-- The key wears the accent the sibling rows use for the name
                 they lead with, and takes the row: a cron's own description
                 is a sentence, so the key elides and the countdown keeps
                 the right edge. -->
            <span class="nm lead">{row.key}</span>
            <span class="n">{row.value}</span>
          </button>
        {/each}
      </div>
    {/if}
  </span>
{/if}
