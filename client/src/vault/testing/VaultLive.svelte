<script lang="ts">
  import { untrack } from 'svelte';

  import type { Connection } from '../../socket';
  import type { HomeWire } from '../../wire/home';
  import VaultPage from '../VaultPage.svelte';

  /**
   * The vault page over a home wire the test can move on the live mount: the
   * home read lands on the mounted page without a remount, which is what
   * removes the row action a form's trigger sat in.
   */
  let {
    connection,
    initial,
    mark = null,
  }: {
    connection: Connection;
    initial: HomeWire;
    mark?: string | null;
  } = $props();

  let wire = $state(untrack(() => initial));

  /** Replace the home wire on the live mount. */
  export function setWire(next: HomeWire): void {
    wire = next;
  }
</script>

<VaultPage {connection} {wire} {mark} />
