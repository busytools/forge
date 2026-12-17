import { SvelteMap } from 'svelte/reactivity';

/** The resting composer height per seat: live row + field line + surface
 * border and foot padding, which the conversation scroller reserves. */
class ComposerRest {
  #held = new SvelteMap<string, number>();
  #last = $state(0);

  of(key: string): number {
    return this.#held.get(key) ?? this.#last;
  }
  set(key: string, px: number): void {
    if (px <= 0) return;
    this.#held.set(key, px);
    this.#last = px;
  }
}

export const composerRest = new ComposerRest();

/** Surface border (1.5px x 2) + composer foot padding (2px). Holds while
 * `.slot` and `.surf` add no gap or padding of their own (web.css:3260-3270). */
export const REST_CHROME = 5;

/** The resting composer height the conversation scroller reserves: 0 until
 * both resting rows have measured. */
export function restingHeight(liveHeight: number, lineRest: number): number {
  return liveHeight > 0 && lineRest > 0 ? liveHeight + lineRest + REST_CHROME : 0;
}
