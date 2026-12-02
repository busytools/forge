<script lang="ts">
  /**
   * The Router over the app's own route store, for mount tests that move the
   * reader while one Router instance stays up.
   *
   * **A prop cannot be changed after `mount`**, and the subscription rule
   * under test is exactly what a route move must not disturb - so the harness
   * drives the same store the shell does rather than remounting the router
   * (which would tear the subscription down between the moves and prove
   * nothing about them).
   */
  import type { HomeRead } from '../home/live';
  import { currentRoute } from '../routes';
  import Router from '../shell/Router.svelte';
  import type { Connection } from '../socket';
  import { DEFAULT_SETTINGS } from '../wire/types';

  let { connection, home }: { connection: Connection | null; home: HomeRead } = $props();
</script>

<Router
  route={$currentRoute}
  settings={DEFAULT_SETTINGS}
  address="127.0.0.1:8790"
  {home}
  failure={null}
  connected={connection !== null}
  {connection}
  notice={null}
  onconnect={() => {}}
/>
