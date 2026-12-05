<script lang="ts">
  import { untrack } from 'svelte';

  import Chevron from '../components/Chevron.svelte';
  import Icon from '../components/Icon.svelte';
  import Prose from './Prose.svelte';
  import { renderInlineProse } from './prose';
  import { joinedLine, previewText } from './text';

  /**
   * One thing the model thought, as a row of the work.
   *
   * **One drawing, two folds.** The session's own fold draws a thought row in
   * a turn's work and a dispatch row draws its instance's thinking in its
   * expansion; a second copy here would be the same row kept in step by hand.
   * The body is markdown - the model writes its reasoning in headings, lists
   * and code, and the view this client replaced had no row for it at all -
   * and the summary
   * line is that markdown rendered inline, from the same renderer and the
   * same escaping as the body, so a row and its open read the marks alike.
   *
   * **The preview is bounded like an ending's.** A 16KB thought otherwise put
   * its whole text in the closed row's DOM text and accessible name - the same
   * wall the ending row caps (#3206). The body keeps the whole text.
   */
  const PREVIEW_MAX = 240;

  let { text, open = false }: { text: string; open?: boolean } = $props();

  /** Whether the row is open; a closed row carries its summary and nothing else. */
  let opened = $state(untrack(() => open));
</script>

<details class="leaf think" bind:open={opened}>
  <summary>
    <Icon name="message-circle-more" class="gl" />
    <!--
      The row's rendered line, which the module produced from escaped input:
      same renderer as the body, raw HTML off.
    -->
    <!-- eslint-disable-next-line svelte/no-at-html-tags -->
    <span class="tn">{@html renderInlineProse(previewText(joinedLine(text), PREVIEW_MAX))}</span>
    <Chevron />
  </summary>
  {#if opened}
    <div class="body">
      <Prose {text} />
    </div>
  {/if}
</details>
