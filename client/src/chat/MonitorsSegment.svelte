<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { monitors } from './monitors.svelte';
  import { stripController } from './strip-controller.svelte';
  import { portal } from './strip-panel';

  /**
   * The monitors row in the strip above the composer: the commands this
   * session is watching, and how each stands.
   *
   * A monitor's call draws in the chat as the call row it is; this row is
   * the live watcher's surface, saying what a session is watching. The
   * output under a monitor is not here: a tail is read off the machine
   * running forge, and this client does not read the server's disk.
   */
  /** The segment and its list, so leaving and opening can be told apart. */
  let segEl: HTMLElement | null = $state(null);
  let listEl: HTMLElement | null = $state(null);
  /** The panel's shared interaction state machine. */
  const panel = stripController({ seg: () => segEl, list: () => listEl });
  /** Whether the panel is drawn. */
  const open = $derived(panel.open);

  const running = $derived(monitors.rows().filter((row) => row.running).length);
</script>

{#if monitors.anything()}
  <span class="sg-seg" class:open bind:this={segEl}>
    <button
      type="button"
      class="sg-tog"
      aria-expanded={open}
      aria-label="the commands this session is watching"
      onclick={panel.toggle}
      onpointerenter={panel.enter}
      onpointerleave={panel.leave}
      onfocusin={panel.focusIn}
      onfocusout={panel.release}
      onkeydown={panel.escape}
    >
      <Icon name="monitors" />
      {`${running} running`}
    </button>

    {#if open}
      <div class="sg-list" bind:this={listEl} style={panel.limits} use:portal={segEl}>
        {#each monitors.rows() as row (row.id)}
          {@const line = `$ ${row.command}`}
          <div
            class="sg-grp"
            role="presentation"
            onpointerenter={panel.enter}
            onpointerleave={panel.leave}
          >
            <button
              type="button"
              class="sg-it"
              class:settled={!row.running}
              title={`${row.name} \u{b7} ${row.label}`}
              onclick={() => {
                // No destination behind a monitor: the row closes the list
                // and that is the whole of it.
                panel.close();
              }}
              onpointerenter={panel.enter}
              onpointerleave={panel.leave}
              onfocusout={panel.release}
              onkeydown={panel.escape}
            >
              {#if row.running}
                <span class="ring"></span>
              {:else if row.completed}
                <Icon name="check" class="ok" />
              {:else}
                <Icon name="x" class="bad" />
              {/if}
              <span class="nm lead">{row.name}</span>
              <span class="n">{row.label}</span>
            </button>
            <div class="sg-sub">{line}</div>
          </div>
        {/each}
      </div>
    {/if}
  </span>
{/if}
