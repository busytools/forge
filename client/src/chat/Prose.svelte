<script lang="ts">
  import { doorTakesFocus, nameDoorRegions, renderProse, renderReport } from './prose';

  /**
   * A block of prose, as markdown.
   *
   * The renderer is a maintained module and its own doc says what it refuses:
   * raw HTML never reaches the page, so a session that quotes a log, a page or
   * a file from someone else's repository cannot run what it quotes.
   *
   * **`report` renders a task ending's body**: the same markdown, with each
   * table wrapped in its own scroll and keyboard door (#3206). Off by
   * default, because the door is the report's alone.
   */
  let {
    text,
    preserveLines = false,
    report = false,
  }: { text: string; preserveLines?: boolean; report?: boolean } = $props();

  const html = $derived(report ? renderReport(text) : renderProse(text, preserveLines));

  /** The rendered node, which the door pass reads after the html lands. */
  let prose: HTMLElement | undefined = $state();

  /**
   * The report's doors, after mount and whenever the rendered html changes.
   *
   * **Only a table past its column needs the tab stop** (#3206): at a wide
   * window the table fits and a tabbable wrapper is a dead stop. The renderer
   * cannot measure, so the client measures and keeps it current as the column
   * resizes. The same pass names duplicate doors page-wide: two ending rows
   * can each draw a "Findings table", and axe's landmark-unique reports it.
   */
  $effect(() => {
    void html;
    const node = prose;
    if (!report || node === undefined) return;
    const sync = (): void => {
      for (const door of node.querySelectorAll<HTMLElement>('.tbl')) {
        if (doorTakesFocus(door.scrollWidth, door.clientWidth)) door.setAttribute('tabindex', '0');
        else door.removeAttribute('tabindex');
      }
      if (typeof document !== 'undefined') nameDoorRegions(document);
    };
    /**
     * **A closing row must not leave a lone "2" behind.**
     * `nameDoorRegions` numbers duplicates in page order, so folding one of
     * two ending rows away leaves the survivor announced "Findings table 2"
     * with no first door anywhere. The cleanup runs while the node is still
     * in the document, so the pass waits a microtask for Svelte to detach it.
     */
    const renumber = (): void => {
      queueMicrotask(() => {
        if (typeof document !== 'undefined') nameDoorRegions(document);
      });
    };
    sync();
    if (typeof ResizeObserver === 'undefined') return renumber;
    const observer = new ResizeObserver(sync);
    observer.observe(node);
    return () => {
      observer.disconnect();
      renumber();
    };
  });
</script>

<!--
  The rendered markdown, which the module produced from escaped input.
  `renderProse` passes no raw HTML through, and markdown-it's own `validateLink`
  refuses a scheme that is not a link.
-->
<!-- eslint-disable-next-line svelte/no-at-html-tags -->
<div class="prose" bind:this={prose}>{@html html}</div>
