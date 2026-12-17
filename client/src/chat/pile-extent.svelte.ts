import { SvelteMap } from 'svelte/reactivity';

/**
 * The queue pile's rendered height per seat.
 *
 * The pile overlays the conversation's foot at z-index 7, above the parked
 * reader's follow circle (z-index 6); the ending-only pile shares the pile's
 * band, z-index and measured extent. Both shapes drive the same lift: while
 * the lift is unclamped (see `followLift` in `Chat.svelte`), the conversation
 * holds the circle clear of either extent, and the stylesheet's own offset
 * stands when none is drawn.
 */
class PileExtent {
  #heights = new SvelteMap<string, number>();

  /** The pile's height for `key`, or 0 when no pile is drawn there. */
  of(key: string): number {
    return this.#heights.get(key) ?? 0;
  }
  /** Publish the pile's rendered height for `key`; a non-positive height clears it. */
  set(key: string, px: number): void {
    if (px <= 0) {
      this.#heights.delete(key);
      return;
    }
    this.#heights.set(key, px);
  }
  /** Forget the seat's pile height when no pile is drawn there. */
  clear(key: string): void {
    this.#heights.delete(key);
  }
}

export const pileExtent = new PileExtent();
