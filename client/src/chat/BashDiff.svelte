<script lang="ts">
  import { bashDiffFigure, type BashEditDiff } from './bash-diff';
  import DiffGrid from './DiffGrid.svelte';

  /**
   * The files a Bash command changed, drawn after its output.
   *
   * Composition, in order:
   * 1. A skipped diff draws its caption alone and nothing else.
   * 2. Otherwise the listed files draw as one panel (a path header per file,
   *    created/deleted chips, and a grid per file), then the caption line
   *    repeats the figure and appends `N more files` when moreFiles is above
   *    zero; with no listed files the caption line is only `N more files`.
   * 3. An unavailable diff adds its `diff unavailable` note - with the changed
   *    paths when the record carries them - beside that content, and a record
   *    with no listed files and no moreFiles draws the note alone.
   *
   * The engine emits `unavailable` beside listed files and `moreFiles` when
   * one changed file could not be diffed (>20 MB or unreadable), so the note
   * rides with the content it does not replace.
   */
  let { diff }: { diff: BashEditDiff } = $props();

  const figure = $derived(bashDiffFigure(diff));
  const changed = $derived(diff.changedFiles.join(', '));
  /**
   * The `moreFiles` caption at every count: the spec and the book fix the
   * wording as `N more files`, the count of one included.
   */
  const more = $derived(diff.moreFiles === 0 ? null : `${diff.moreFiles} more files`);
</script>

{#if diff.skipped}
  <div class="patchline"><span class="patchmark">diff skipped (destructive git command)</span></div>
{:else}
  {#if diff.files.length > 0}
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
  {#if diff.unavailable}
    <!-- prettier-ignore -->
    <div class="patchline"><span class="patchmark">diff unavailable</span>{#if changed !== ''}<span class="patchsize">changed: {changed}</span>{/if}</div>
  {/if}
{/if}
