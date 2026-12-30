<script lang="ts">
  import { bashDiffFigure, type BashEditDiff } from './bash-diff';
  import DiffGrid from './DiffGrid.svelte';

  /**
   * The files a Bash command changed, drawn after its output: one panel with a
   * path header per listed file, a grid per file, and the caption the row
   * shares with its closed figure. Skipped and unavailable diffs are captions
   * of their own, and a diff with no listed files draws only its moreFiles
   * caption.
   */
  let { diff }: { diff: BashEditDiff } = $props();

  const figure = $derived(bashDiffFigure(diff));
  const changed = $derived(diff.changedFiles.join(', '));
  const more = $derived(
    diff.moreFiles === 0
      ? null
      : diff.moreFiles === 1
        ? '1 more file'
        : `${diff.moreFiles} more files`,
  );
</script>

{#if diff.skipped}
  <div class="patchline"><span class="patchmark">diff skipped (destructive git command)</span></div>
{:else if diff.unavailable}
  <!-- prettier-ignore -->
  <div class="patchline"><span class="patchmark">diff unavailable</span>{#if changed !== ''}<span class="patchsize">changed: {changed}</span>{/if}</div>
{:else if diff.files.length > 0}
  <div class="code panel">
    {#each diff.files as file, at (at)}
      <div class="filehead">
        <span class="fh-path">{file.path}</span>
        {#if file.created}<span class="fh-chip new">created</span>{/if}
        {#if file.deleted}<span class="fh-chip del">deleted</span>{/if}
      </div>
      <DiffGrid pieces={file.hunks} path={file.path} added={file.created} />
    {/each}
  </div>
  <!-- prettier-ignore -->
  <div class="patchline">{#if figure !== null}<span class="patchsize">{figure}</span>{/if}{#if more !== null}<span class="patchmark">{more}</span>{/if}</div>
{:else if more !== null}
  <div class="patchline"><span class="patchmark">{more}</span></div>
{/if}
