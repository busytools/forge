<script lang="ts">
  import type { Connection } from '../socket';
  import { watchModels, type ModelsRead } from './live';
  import ModelsBody from './ModelsBody.svelte';
  import { heldUpdatesLine } from './view';

  /**
   * The models page's route: the subject it watches, and what the page draws
   * before the read lands or when the server turns it down.
   *
   * The subscription is this page's own and goes with it: the composer's
   * dictation panel watches the same subject from a subscription of its own,
   * and a page that was left must not leave forge encoding a read nobody
   * sees.
   */
  let { connection, mark = null }: { connection: Connection | null; mark?: string | null } =
    $props();

  let read = $state<ModelsRead>({ wire: null, refused: null });
  /** How many frames the socket could not place, held for the page to say. */
  const held = $derived(read.heldPatches?.length ?? 0);

  $effect(() => {
    const open = connection;
    if (open === null) return;
    return watchModels(open).subscribe((value) => {
      read = value;
    });
  });
</script>

{#if read.refused !== null}
  <main class="wrap models-page">
    {#if held > 0}
      <!-- Rule 25: a frame this client cannot read is kept and said, even
           when the read carrying it was refused. -->
      <p class="pending notice">{heldUpdatesLine(held)}</p>
    {/if}
    <!-- The server turned the subscription down, in its own words. The
         address is not what is wrong, so the door is not what is drawn. -->
    <p class="pending">This forge would not answer for the models: {read.refused}</p>
  </main>
{:else if read.wire === null}
  <main class="wrap models-page"><p class="pending">Reading the models...</p></main>
{:else}
  <ModelsBody wire={read.wire} {mark} resyncing={read.resyncing === true} {held} />
{/if}
