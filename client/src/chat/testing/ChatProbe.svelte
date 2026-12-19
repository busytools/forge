<script lang="ts">
  import { untrack } from 'svelte';

  import Chat from '../Chat.svelte';
  import type { Connection } from '../../socket';
  import type { SessionSlot } from '../../wire/types';

  /**
   * The real column with an action a test runs inside an effect flush.
   *
   * Some flushes only exist when a state write comes from a `$effect` - the
   * deferred block commit is one - and a test calling its own setter runs in
   * event context instead. `fire` arms the effect; `action` runs as that
   * effect's body, so whatever it touches is a write from an effect.
   */
  let {
    connection,
    slot,
    action,
  }: {
    connection: Connection;
    slot: SessionSlot;
    action: () => void;
  } = $props();

  let armed = $state(false);

  $effect(() => {
    if (!armed) return;
    untrack(() => action());
  });

  /** Run `action` inside an effect flush. */
  export function fire(): void {
    armed = true;
  }
</script>

<Chat {connection} {slot} />
