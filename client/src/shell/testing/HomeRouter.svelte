<script lang="ts">
  /**
   * The Router with a home record and route a test can move.
   *
   * **A prop cannot be changed after `mount`**, and the leaving home branch
   * under test is reached by a route move followed by a home read resetting
   * from an effect - the shape the shell's own connection subscription
   * produces. Both records live in state here for that.
   */
  import type { HomeRead } from '../../home/live';
  import type { Route } from '../../routes';
  import type { Connection } from '../../socket';
  import { DEFAULT_SETTINGS } from '../../wire/types';
  import Router from '../Router.svelte';

  let { initial, connection = null }: { initial: HomeRead; connection?: Connection | null } =
    $props();

  let route = $state<Route>({ name: 'home' });

  // svelte-ignore state_referenced_locally
  let home = $state<HomeRead>(initial);
  let epoch = $state(0);
  let sampled = $state('');

  // The loading record a new subscription publishes synchronously, inside the
  // effect flush - which is what defers the block's DOM commit.
  $effect(() => {
    if (epoch === 0) return;
    home = { wire: null, refused: null, failed: null, report: null };
  });

  // What the home has drawn by the time the effects after the reset run.
  $effect(() => {
    if (epoch === 0) return;
    sampled = document.querySelector('.fleet-name')?.textContent ?? '(none)';
  });

  /** Hand the router another home record, as the subscription does. */
  export function publish(record: HomeRead): void {
    home = record;
  }

  /** Move the route off the home. */
  export function leave(): void {
    route = { name: 'connect' };
  }

  /** Come back to the home while the subscription resets its wire to null. */
  export function enter(): void {
    route = { name: 'home' };
    epoch += 1;
  }

  /** The project name the home drew through the deferred window. */
  export function drawnInWindow(): string {
    return sampled;
  }
</script>

<Router
  {route}
  settings={DEFAULT_SETTINGS}
  address="127.0.0.1:8790"
  {home}
  failure={null}
  connected={true}
  {connection}
  notice={null}
  onconnect={() => {}}
/>
