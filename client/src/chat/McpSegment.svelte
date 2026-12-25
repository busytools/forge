<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { mcp } from './mcp.svelte';
  import { stripController } from './strip-controller.svelte';
  import { portal } from './strip-panel';

  /**
   * The MCP row in the strip above the composer: the servers this session's
   * record reported, each with the status depth the wire carries - the tools a
   * connected server offers, the command or URL backing it, the reason a
   * failed one gives.
   *
   * **The row shows as much as the wire has, because this is where the status
   * lives now.** The inspector's section said the same thing in fewer words;
   * the rows are inert for now (a pick closes the list), and the run-a-command
   * page reads off them later.
   */
  /** The segment and its list, so leaving and opening can be told apart. */
  let segEl: HTMLElement | null = $state(null);
  let listEl: HTMLElement | null = $state(null);
  /** The panel's shared interaction state machine. */
  const panel = stripController({ seg: () => segEl, list: () => listEl });
  /** Whether the panel is drawn. */
  const open = $derived(panel.open);

  /** The servers themselves: the read's own failure row is not one of them. */
  const count = $derived(mcp.rows().filter((row) => !row.synthetic).length);
</script>

{#if mcp.anything()}
  <span class="sg-seg" class:open bind:this={segEl}>
    <button
      type="button"
      class="sg-tog"
      aria-expanded={open}
      aria-label="the MCP servers this session reported"
      onclick={panel.toggle}
      onpointerenter={panel.enter}
      onpointerleave={panel.leave}
      onfocusin={panel.focusIn}
      onfocusout={panel.release}
      onkeydown={panel.escape}
    >
      <Icon name="mcp" />
      {count === 0 ? 'MCP failed' : `${count} MCP${count === 1 ? '' : 's'}`}
    </button>

    {#if open}
      <div class="sg-list" bind:this={listEl} style={panel.limits} use:portal={segEl}>
        <!-- Rows key on the server's name, which is unique in a session's
             own snapshot. -->
        {#each mcp.rows() as row (row.name)}
          <!-- The group holds while the pointer is anywhere inside it, the
               sub-lines included: they carry no row of their own, and a
               pointer entering the panel over one is landing on the panel.
               `role="presentation"` is what the compiler's a11y check asks
               of a plain div carrying pointer handlers. -->
          <div
            class="sg-grp"
            role="presentation"
            onpointerenter={panel.enter}
            onpointerleave={panel.leave}
          >
            <button
              type="button"
              class="sg-it"
              title={`${row.k} \u{b7} ${row.v}`}
              onclick={() => {
                // No destination yet: the row closes the list, and the
                // run-a-command page hangs off it later.
                panel.close();
              }}
              onpointerenter={panel.enter}
              onpointerleave={panel.leave}
              onfocusout={panel.release}
              onkeydown={panel.escape}
            >
              <span class="nm lead">{row.k}</span>
              <span class="n">{row.v}</span>
            </button>
            {#if row.command !== null}
              <!-- A remote server is reached rather than run, and the URL
                   says which without a second field. -->
              {@const line = `${row.command.startsWith('http') ? 'reaches' : 'runs'} ${row.command}`}
              <div class="sg-sub">{line}</div>
            {/if}
            {#if row.tools.length > 0}
              {@const line = `tools ${row.tools.join(', ')}`}
              <div class="sg-sub">{line}</div>
            {/if}
            {#if row.reason !== null}
              <div class="sg-sub bad">{row.reason}</div>
            {/if}
          </div>
        {/each}
      </div>
    {/if}
  </span>
{/if}
