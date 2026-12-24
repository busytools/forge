<script lang="ts">
  import { untrack } from 'svelte';

  import Chat from '../Chat.svelte';
  import type { Connection } from '../../socket';
  import type { SessionSlot } from '../../wire/types';

  /**
   * The column with a pending-vault fact the test can flip on the live mount.
   *
   * **A live prop rather than a remount**: a resolved ask flips the fact on the
   * column the reader is already looking at, so the switch tests flip it the
   * way the app does.
   */
  let {
    connection,
    slot,
    initial = true,
  }: { connection: Connection; slot: SessionSlot; initial?: boolean } = $props();

  let pending = $state(untrack(() => initial));

  /** Flip the pending-vault fact, the way a resolved ask does. */
  export function flip(): void {
    pending = !pending;
  }
</script>

<Chat {connection} {slot} vaultAskPending={pending} />
