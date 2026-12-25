<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { askReveal } from '../session/scroll-ask';
  import { memoryLabel } from '../session/view';
  import { processes, type ProcessRow } from './processes.svelte';
  import { stripController } from './strip-controller.svelte';
  import { portal } from './strip-panel';

  /**
   * The batch row in the strip above the composer: the seat's running calls,
   * agents-style - how many there are, what they hold together, and the way
   * into each.
   *
   * **The live task set names the rows; the walk supplies the figures.** A
   * row is a running call - backgrounded, or a long foreground one the CLI
   * tracks while it runs - led by the CLI's own description, and adopts the
   * scanned process its command names for memory and pid - the join the view
   * this client replaced made, ported, read from one store so the glance and
   * the list cannot disagree. A call the walk missed still draws, without a
   * figure, wearing its kind tag. Nothing else walks in: MCP servers,
   * grandchildren and detached processes are not batch work.
   *
   * **Nothing here pops.** A row leaving the live set is the settlement - it
   * is kept to the turn's close and nothing flashes for it - and so is a row
   * the conversation reports stopped while the registry still lists it, which
   * is what a `TaskStop` leaves behind. What rides along is the agents row's
   * own marks: the work spinner while anything is in flight, the check once
   * everything has settled.
   */

  /** The segment and its list, so leaving and opening can be told apart. */
  let segEl: HTMLElement | null = $state(null);
  let listEl: HTMLElement | null = $state(null);

  const live = $derived(processes.rows());
  /**
   * The order the open list shows.
   *
   * The store sorts by memory and the walk moves every beat, so a live order
   * would re-shuffle under the pointer. Held from the open, and refreshed
   * only while the list is shut.
   */
  let held: ProcessRow[] | null = $state(null);
  /** The panel's shared interaction state machine, holding the row order per open. */
  const panel = stripController({
    seg: () => segEl,
    list: () => listEl,
    onOpen: () => {
      held = live;
    },
    onClose: () => {
      held = null;
    },
  });
  /** Whether the panel is drawn. */
  const open = $derived(panel.open);
  const listed = $derived(held ?? live);

  const running = $derived(processes.running());
  const settled = $derived(processes.settledCount());
  const total = $derived(processes.totalBytes());

  /**
   * The toggle's one line, joined rather than interleaved with blocks.
   *
   * **Svelte trims whitespace at a block's start**, so a separator written
   * inside its own `{#if}` lost the space before it and the row read
   * `2 running\u{b7} 1.8 GB`. The agents sibling joins its string for the
   * same reason, and its test pins the spaced form.
   */
  const label = $derived.by(() => {
    const parts = [`${running} running`];
    if (total > 0) parts.push(memoryLabel(total));
    if (settled > 0) parts.push(`${settled} settled`);
    return parts.join(' \u{b7} ');
  });

  /** A row's right-hand figure, joined for the same reason; the kind stands
   *  where nothing was measured. */
  const figureOf = (row: ProcessRow): string => {
    if (row.ended_ms !== null) return `ended ${endedAt(row.ended_ms)}`;
    const parts: string[] = [];
    if (row.memory_bytes !== null) parts.push(memoryLabel(row.memory_bytes));
    if (row.pid !== null) parts.push(`pid ${row.pid}`);
    return parts.length > 0 ? parts.join(' \u{b7} ') : row.kind;
  };

  /** When a settled call ended, as a plain clock time. */
  const endedAt = (ms: number) =>
    new Date(ms).toLocaleTimeString(undefined, {
      hour: '2-digit',
      minute: '2-digit',
      hour12: false,
    });
</script>

{#if processes.anything()}
  <span class="sg-seg" class:open bind:this={segEl}>
    <button
      type="button"
      class="sg-tog"
      aria-expanded={open}
      aria-label="the processes this seat has running"
      onclick={panel.toggle}
      onpointerenter={panel.enter}
      onpointerleave={panel.leave}
      onfocusin={panel.focusIn}
      onfocusout={panel.release}
      onkeydown={panel.escape}
    >
      <Icon name="processes" />
      <!-- The mark mirrors the agents row: the spinner means work in flight,
           and a seat whose batch work has all settled wears the check
           instead of a spinner over a "0 running". -->
      {#if running > 0}
        <span class="ring" aria-hidden="true"></span>
      {:else}
        <Icon name="check" class="ok" />
      {/if}
      {label}
    </button>

    {#if open}
      <div class="sg-list" bind:this={listEl} style={panel.limits} use:portal={segEl}>
        {#each listed as row (row.key)}
          <button
            type="button"
            class="sg-it"
            class:settled={row.settled}
            title={row.command}
            onclick={() => {
              // The row's own call is where the detail lives: reveal closes
              // the list and takes the column to the Bash row, which opens
              // and flashes. A call forge never saw a card for has no row to
              // reach, so the click closes and nothing more is promised.
              if (row.tool_use_id !== null) askReveal(row.tool_use_id);
              panel.close();
            }}
            onpointerenter={panel.enter}
            onpointerleave={panel.leave}
            onfocusout={panel.release}
            onkeydown={panel.escape}
          >
            {#if row.settled}
              {#if row.failed}
                <Icon name="x" class="bad" />
              {:else}
                <Icon name="check" class="ok" />
              {/if}
            {/if}
            <span class="nm lead">{row.headline}</span>
            <span class="n">{figureOf(row)}</span>
          </button>
        {/each}
      </div>
    {/if}
  </span>
{/if}
