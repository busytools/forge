<script lang="ts">
  /**
   * The pile and the box as the page composes them. The page root is
   * `.session-page` (`Session.svelte`): the queue sits inside the chat column
   * (in the page, inside `Session.svelte`'s `.conv-body`, which wraps Chat's
   * output) and the composer wrapper follows `.conv-body` as a direct child
   * of `main.chat`. This harness flattens only Queue's level - Queue is a
   * direct child of `main.chat` here, while the composer wrapper sits where
   * the page puts it, inside `main.chat` - so the queue's keyboard walk and
   * its handbacks to the box still find each other the way the page does:
   * Queue and Composer locate their counterpart through
   * `.closest('.session-page')` and then `.composer` or
   * `.pile [role="listbox"]`.
   *
   * **A test harness, because `mount` alone cannot hand a new `rows`.** The
   * walk's two handbacks are about the pile CHANGING under the reader - the
   * row it points at leaving, the whole pile emptying - and both only happen
   * on a re-render with new props. `page.rows` is what a re-render is.
   */
  import type { Connection } from '../../socket';
  import type { QueuedPromptRow } from '../../session/wire';
  import type { SessionSlot } from '../../wire/types';
  import Queue from '../Queue.svelte';

  let {
    rows,
    slot,
    connection,
  }: {
    rows: QueuedPromptRow[];
    slot: SessionSlot;
    connection: Connection;
  } = $props();

  // The initial value is the point: this is a page standing still, and a test
  // moves it by setting `page.rows` rather than by mounting it again.
  // svelte-ignore state_referenced_locally
  let held = $state<QueuedPromptRow[]>(rows);

  /** What a test re-renders with: `harness.page.rows = []` is the pile emptying. */
  export const page = {
    get rows() {
      return held;
    },
    set rows(next: QueuedPromptRow[]) {
      held = next;
    },
  };
</script>

<div class="session-page">
  <main class="chat">
    <Queue rows={held} {slot} {connection} />
    <div class="composer">
      <!-- The composer's own editor name, so the census reads it as the box it imitates. -->
      <textarea data-editor="composer"></textarea>
    </div>
  </main>
</div>
