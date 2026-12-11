<script lang="ts">
  import type { Snippet } from 'svelte';

  import { isMeasured, keptMounted, scrollMoves } from './virtualizer-stub';

  /**
   * A stand-in for `virtua`'s `Virtualizer`, for tests that have to see what
   * the popover hands the list rather than what the list draws.
   *
   * The real one measures through APIs jsdom does not implement, so this stub
   * draws every item and records the scroll requests and the keep-mounted
   * index, which is what lets `AutocompletePopover.test.ts` assert that every
   * candidate reaches the list, that the marked row stays mounted for the
   * active-descendant, and where a mark move asks the list to scroll.
   *
   * Test support rather than a page: nothing the app ships imports this file.
   */
  let {
    data = [],
    getKey,
    keepMounted,
    itemProps,
    children,
  }: {
    data?: unknown[];
    getKey?: (item: unknown, at: number) => string | number;
    keepMounted?: readonly number[];
    itemProps?: (payload: { item: unknown; index: number }) => Record<string, unknown> | undefined;
    children?: Snippet<[unknown, number]>;
  } = $props();

  /** Where the list was asked to scroll, which a case reads back. */
  export function scrollToIndex(
    at: number,
    options?: { align?: 'start' | 'center' | 'end' | 'nearest' },
  ): void {
    scrollMoves.push({ at, align: options?.align ?? null });
  }

  /**
   * A measured window, like the real list once its observer has reported. The
   * number is the page's own: 40vh of a 620px-high window (web.css caps the
   * window at `min(333px, 40vh)`), measured at 800x620. It is a stand-in, not
   * a figure the code depends on; the real list measures its own.
   *
   * A case can start the list unmeasured (`setMeasured(false)` in the record
   * module) to exercise the popover's retry: the real window reads 0 until
   * its observer reports.
   */
  export function getViewportSize(): number {
    return isMeasured() ? 248 : 0;
  }

  // The keep-mounted asks, as the popover hands them over: compared by
  // content, because it builds a fresh array every time it renders.
  $effect.pre(() => {
    const key = JSON.stringify(keepMounted ?? null);
    if (JSON.stringify(keptMounted.at(-1) ?? null) === key) return;
    keptMounted.push(keepMounted ?? []);
  });
</script>

<!-- One wrapper per item, as the real list's own item elements are: the
     wrapper carries no role, so the options inside stay owned by the listbox. -->
{#each data as item, at (getKey === undefined ? at : getKey(item, at))}
  {@const attrs = itemProps?.({ item, index: at }) ?? {}}
  <div {...attrs}>
    {@render children?.(item, at)}
  </div>
{/each}
