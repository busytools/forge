<script lang="ts">
  import { diffLanguage, type DiffPiece } from './bash-diff';
  import DiffGrid from './DiffGrid.svelte';

  /**
   * A call's patch: the grid inside the same panel a Read draws, with a format
   * strip when the file names one.
   *
   * The grid itself is `DiffGrid`; the language strip reads the same
   * `diffLanguage` derivation the grid tokenises with, so the two cannot
   * drift.
   */
  let {
    pieces,
    path,
    added = false,
    bare = false,
  }: {
    pieces: DiffPiece[];
    /** The file the patch is in, which names the grammar. */
    path: string;
    /** Whether the change only adds, so no old-number column draws. */
    added?: boolean;
    /** Whether the change is the call's own two sides, which have no positions. */
    bare?: boolean;
  } = $props();

  const language = $derived(diffLanguage(pieces, path));
</script>

<!-- The patch box in the same panel a Read draws: border, panel ground and a
     label strip naming the format, with the diff's rows inside it. -->
<div class="code panel">
  {#if language !== null}<div class="lang">{language}</div>{/if}
  <DiffGrid {pieces} {path} {added} {bare} />
</div>
