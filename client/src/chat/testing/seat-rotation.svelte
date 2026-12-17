<script lang="ts">
  import Chat from '../Chat.svelte';
  import type { Connection } from '../../socket';
  import type { SessionSlot } from '../../wire/types';

  /**
   * The column driven across an arbitrary list of seats by index.
   *
   * Seat-switch flips between two seats; the working-set cap needs to drive
   * past the cap and back, so a test calls `show(index)` to move the route to
   * any seat in the list.
   */
  let { connection, seats }: { connection: Connection; seats: [SessionSlot, ...SessionSlot[]] } =
    $props();

  let at = $state(0);

  /** Show the seat at `index`, the way a switch or a return moves the route. */
  export function show(index: number): void {
    at = index;
  }

  const slot = $derived(seats[at] ?? seats[0]);
</script>

<Chat {connection} {slot} />
