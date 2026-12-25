<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { connectors } from './connectors.svelte';
  import { stripController } from './strip-controller.svelte';
  import { portal } from './strip-panel';

  /**
   * The connectors row in the strip above the composer: the seat's own
   * connector subscriptions - Gotify apps and Slack targets - and nothing
   * when it holds none.
   *
   * **Each seat reads its own.** The sets cross per project with a `team_role`
   * owner on every subscription, so the orchestrator's page reads the
   * no-owner set and a thread's page its own label's; the filter lives in
   * `seatConnectorRows`.
   *
   * **Nothing pops here, deliberately.** A subscription change already lands
   * in the chat when a message arrives, and the maintainer ruled the segment need only
   * show and open - so no mark, no flash, no click-through: the rows are the
   * detail.
   */

  /** The segment and its list, so leaving and opening can be told apart. */
  let segEl: HTMLElement | null = $state(null);
  let listEl: HTMLElement | null = $state(null);
  /** The panel's shared interaction state machine. */
  const panel = stripController({ seg: () => segEl, list: () => listEl });
  /** Whether the panel is drawn. */
  const open = $derived(panel.open);

  const count = $derived(connectors.count());
</script>

{#if connectors.anything()}
  <span class="sg-seg" class:open bind:this={segEl}>
    <button
      type="button"
      class="sg-tog"
      aria-expanded={open}
      aria-label="the connector subscriptions this seat holds"
      onclick={panel.toggle}
      onpointerenter={panel.enter}
      onpointerleave={panel.leave}
      onfocusin={panel.focusIn}
      onfocusout={panel.release}
      onkeydown={panel.escape}
    >
      <!-- BOTH marks lead the toggle: it is the pair's subject, and the bell
           alone would draw identically to a gotify row (same sprite path). -->
      <Icon name="gotify" />
      <Icon name="slack" />
      {`${count} subscription${count === 1 ? '' : 's'}`}
    </button>

    {#if open}
      <div class="sg-list" bind:this={listEl} style={panel.limits} use:portal={segEl}>
        {#each connectors.rows() as row (`${row.kind}:${row.id}`)}
          <button
            type="button"
            class="sg-it"
            title={`${row.key} \u{b7} ${row.value}`}
            onclick={() => {
              // No destination behind a subscription: the row closes the
              // list and that is the whole of it.
              panel.close();
            }}
            onpointerenter={panel.enter}
            onpointerleave={panel.leave}
            onfocusout={panel.release}
            onkeydown={panel.escape}
          >
            <!-- The connector's own glyph leads, so a glance tells slack from
                 gotify without reading the row. The key elides like the
                 siblings' middle column: an applications list can run long. -->
            <Icon name={row.kind} />
            <span class="tx">{row.key}</span>
            <span class="n">{row.value}</span>
          </button>
        {/each}
      </div>
    {/if}
  </span>
{/if}
