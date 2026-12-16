<script lang="ts">
  import Chat from '../Chat.svelte';
  import type { Connection } from '../../socket';
  import type { SessionSlot } from '../../wire/types';

  /** The column driven across many seats, for the held-set cases. */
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
