<script lang="ts">
  import Chevron from '../components/Chevron.svelte';
  import Icon from '../components/Icon.svelte';
  import { bytes } from './numbers';
  import type { AttachedFile } from './units';

  /**
   * One thing a turn attached: the line the chat draws for it, and - for an
   * image whose payload rode - the picture it opens onto.
   *
   * **The same click-to-expand shape a tool result's image draws** (`Call`):
   * a native `<details>` whose open state is held here, with the picture
   * rendered only while it is open so a column of closed rows pays no decode.
   * A document, or an image the wire sent no payload for (a URL, a read turn's
   * measured row), is the line alone - there is nothing to open.
   */
  let { file }: { file: AttachedFile } = $props();

  let opened = $state(false);
</script>

{#if file.kind === 'image' && file.data !== null}
  <details class="attshot" bind:open={opened}>
    <summary class="attrow">
      <Icon name="read" class="gl" />
      <span>{file.mime ?? file.kind}</span>
      {#if file.bytes !== null}<span class="n">{bytes(file.bytes)}</span>{/if}
      <Chevron />
    </summary>
    {#if opened}
      <div class="shot">
        <img
          src={`data:${file.mime ?? 'image/png'};base64,${file.data}`}
          alt={file.mime ?? file.kind}
        />
      </div>
    {/if}
  </details>
{:else}
  <div class="attrow">
    <Icon name="read" class="gl" />
    <span>{file.mime ?? file.kind}</span>
    {#if file.bytes !== null}<span class="n">{bytes(file.bytes)}</span>{/if}
  </div>
{/if}
