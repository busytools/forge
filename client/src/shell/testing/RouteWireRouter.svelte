<script lang="ts">
  /**
   * The Router over a route and home record a test can move, for the branches
   * that read the home wire outside the home route.
   *
   * A prop cannot be changed after `mount`, so both live in state here, and a
   * reset effect mirrors the shell's connection subscription publishing its
   * loading record synchronously from inside an effect flush.
   */
  import type { HomeRead } from '../../home/live';
  import type { Route } from '../../routes';
  import type { Connection } from '../../socket';
  import { DEFAULT_SETTINGS } from '../../wire/types';
  import Router from '../Router.svelte';

  let {
    initialRoute,
    initial,
    connection,
  }: { initialRoute: Route; initial: HomeRead; connection: Connection } = $props();

  // svelte-ignore state_referenced_locally
  let route = $state<Route>(initialRoute);
  // svelte-ignore state_referenced_locally
  let home = $state<HomeRead>(initial);
  let epoch = $state(0);

  // The loading record a new subscription publishes synchronously, inside the
  // effect flush - which is what defers the block's DOM commit.
  $effect(() => {
    if (epoch === 0) return;
    home = { wire: null, refused: null, failed: null, report: null };
  });

  let sampled = $state('');

  // What the page drew by the time the effects after the reset run, before the
  // deferred commit removes the leaving branch.
  $effect(() => {
    if (epoch === 0) return;
    sampled = document.body.textContent ?? '';
  });

  /** Reset the home wire from inside an effect flush, optionally moving route too. */
  export function resetWire(whileRoute: Route | null = null): void {
    if (whileRoute !== null) route = whileRoute;
    epoch += 1;
  }

  /** The text the leaving branch drew through the deferred window. */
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
