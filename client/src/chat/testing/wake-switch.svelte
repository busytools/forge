<script lang="ts">
  import Chat from '../Chat.svelte';
  import type { Connection } from '../../socket';
  import type { SessionSlot } from '../../wire/types';

  /**
   * The column with the waking prop a test can flip, the way the session page
   * flips it when a seat starts coming up.
   */
  let { connection, slot }: { connection: Connection; slot: SessionSlot } = $props();

  let waking = $state(false);

  /** Flip the waking flag on the mounted column. */
  export function flip(): void {
    waking = !waking;
  }
</script>

<Chat {connection} {slot} {waking} />
