/**
 * What the stubbed virtualiser was handed and asked for, which the popover's
 * tests read: jsdom measures nothing, so what they can assert is what the
 * popover HANDS the list rather than what the list then draws.
 *
 * Test support rather than a page: only a test imports this file.
 */

/** One scroll request, as the popover made it. */
export interface ScrollMove {
  /** The index of the item it asked for, counting the group headings. */
  at: number;
  /** The alignment it asked for, or `null` when it named none. */
  align: string | null;
}

/** Every request since the module loaded, cleared between cases. */
export const scrollMoves: ScrollMove[] = [];

/** The indexes the popover asked the list to keep mounted, latest last. */
export const keptMounted: (readonly number[])[] = [];

/** Whether the stubbed window has a measured size; the real one starts at 0. */
let measured = true;

/** Start the list unmeasured, as the real one is until its observer reports. */
export function setMeasured(next: boolean): void {
  measured = next;
}

/** Whether the stub reports a measured window. */
export function isMeasured(): boolean {
  return measured;
}

/**
 * Clear the record, which a case calls once its mount has settled.
 *
 * It also restores the measured window, so a case that wants an unmeasured
 * one calls `setMeasured(false)` AFTER this, not before.
 */
export function resetScrollMoves(): void {
  scrollMoves.length = 0;
  keptMounted.length = 0;
  measured = true;
}
