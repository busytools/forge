import { SvelteMap } from 'svelte/reactivity';

/** The composer heights per seat: the resting height the conversation scroller
 * reserves, and the live box height above the column foot (the whole composer
 * including transient lanes such as a notice, dock ask, take card or paste
 * row). */
class ComposerRest {
  #held = new SvelteMap<string, number>();
  #live = new SvelteMap<string, number>();
  #last = $state(0);

  of(key: string): number {
    return this.#held.get(key) ?? this.#last;
  }
  set(key: string, px: number): void {
    if (px <= 0) return;
    this.#held.set(key, px);
    this.#last = px;
  }
  /** The composer's live box height above the column foot for `key`: the
   * resting height until a live measurement is published. */
  liveOf(key: string): number {
    return this.#live.get(key) ?? this.of(key);
  }
  setLive(key: string, px: number): void {
    if (px <= 0) return;
    this.#live.set(key, px);
  }
  /** Forget every seat's heights and the last resting fallback. */
  reset(): void {
    this.#held.clear();
    this.#live.clear();
    this.#last = 0;
  }
}

export const composerRest = new ComposerRest();

/** Surface border (1.5px x 2) + composer foot padding (2px). Holds while
 * `.slot` in `web.css` adds no gap or padding of its own and the
 * `.surf .slot > .line` row's own padding (`padding: 10px 12px 10px 14px`)
 * rides inside its measured height. */
export const REST_CHROME = 5;

/** The resting composer height the conversation scroller reserves: 0 until
 * both resting rows have measured. */
export function restingHeight(liveHeight: number, lineRest: number): number {
  return liveHeight > 0 && lineRest > 0 ? liveHeight + lineRest + REST_CHROME : 0;
}

/**
 * The live composer extent above the column foot for the queue pile: the
 * composer box's height plus its foot padding, reaching up to the top of the
 * highest open popover (`popTops`, the `.ac` list or `.pop` dictation panel).
 *
 * A box with no measured height answers 0, so nothing is published before
 * layout exists (jsdom's zero rects).
 */
export function liveExtent(
  boxTop: number,
  boxBottom: number,
  popTops: readonly number[],
  foot: number,
): number {
  if (!(boxBottom > boxTop)) return 0;
  let top = boxTop;
  for (const at of popTops) if (at < top) top = at;
  return Math.round(boxBottom - top) + foot;
}
