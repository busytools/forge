<script lang="ts">
  import { bytes } from '../chat/numbers';
  import Icon from '../components/Icon.svelte';
  import type { PastedImage } from './paste';

  /**
   * One image a draft carries, as the composer draws it.
   *
   * Three states, each drawn as itself: the paste whose bytes are still
   * coming, the image ready with the thumbnail its payload draws, and the
   * paste the box refused with the reason it refused it. The remove control
   * is a real button, so it is reachable by keyboard as well as by touch, and
   * the thumbnail carries a name for a reader who cannot see it.
   *
   * **The press says how it came.** A keyboard activation (Enter or Space on
   * the focused button) reports itself, because the chip and its button go on
   * removal and the composer has to take the keyboard back; a pointer press
   * leaves focus where the browser puts it rather than raising a phone's
   * keyboard over the draft.
   */
  let { image, onremove }: { image: PastedImage; onremove: (fromKeyboard: boolean) => void } =
    $props();
</script>

<div class="paste" class:bad={image.state === 'error'}>
  {#if image.state === 'ready' && image.data !== null}
    <img
      class="thumb"
      src={image.thumb ?? `data:${image.mime};base64,${image.data}`}
      alt={`preview of ${image.name}`}
    />
  {:else}
    <span class="thumb wait" aria-hidden="true">
      {#if image.state === 'error'}<Icon name="warning" />{/if}
    </span>
  {/if}
  <span class="name" title={image.name}>{image.name}</span>
  <!-- **One live region per chip, whose words change with its state.** The
       reading notice is what a screen reader first hears; the refused reason
       that replaces it has to be announced too, or the paste ends in
       silence and the reader never learns why nothing attached. -->
  <span role="status">
    {#if image.state === 'reading'}
      <span class="size">reading…</span>
    {:else if image.state === 'error'}
      <span class="why">{image.reason}</span>
    {:else if image.bytes !== null}
      <span class="size">{bytes(image.bytes)}</span>
    {/if}
  </span>
  <button
    type="button"
    class="x"
    aria-label={`remove ${image.name}`}
    title={`remove ${image.name}`}
    onclick={(event: MouseEvent) => onremove(event.detail === 0)}
  >
    <Icon name="x" />
  </button>
</div>
