<script lang="ts">
  import type { Connection } from '../../socket';
  import type { SessionSlot } from '../../wire/types';
  import Review from '../Review.svelte';

  /**
   * The review page with a seat it can be handed to.
   *
   * **The page is mounted once with an unkeyed `slot` prop** and the shell
   * hands it another seat on a step, so a slot change is what the page's own
   * teardown is read at - remounting would clear the state the cleanup exists
   * to reset.
   */
  let {
    connection,
    first,
    second,
    dictation,
  }: {
    connection: Connection;
    first: SessionSlot;
    second: SessionSlot;
    dictation: boolean;
  } = $props();

  let forward = $state(true);

  /** Hand the page the other seat; a second call hands it back. */
  export function flip(): void {
    forward = !forward;
  }

  const slot = $derived(forward ? first : second);
</script>

<Review {connection} {slot} {dictation} />
