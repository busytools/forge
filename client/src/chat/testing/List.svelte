<script lang="ts">
  import { onMount, type Snippet } from 'svelte';
  import { SvelteSet } from 'svelte/reactivity';

  import {
    boxes,
    cacheChanges,
    caches,
    element,
    gate,
    keptMounted,
    layout,
    list,
    moves,
    pins,
    records,
    register,
    reported,
  } from './records';

  /**
   * A stand-in for `virtua`'s list, for tests that have to see what the column
   * HANDS it rather than what it draws.
   *
   * **The compensation is read once, as the row count changes** - and this
   * records exactly there, so a test sees the pair `virtua` would. Which
   * change carries it, and why, is `conversation.ts`'s `movedHead`.
   */
  let {
    data = [],
    shift = false,
    keepMounted,
    itemSize,
    getKey,
    itemProps,
    cache,
    onscroll,
    children,
    ...rest
  }: {
    data?: unknown[];
    shift?: boolean;
    /** The items the column keeps mounted outside the window, recorded below. */
    keepMounted?: readonly number[];
    /** The seed the column gives unmeasured rows, landed where a test can read it. */
    itemSize?: number;
    /**
     * The cache snapshot the column hands a fresh mount: the real list reads
     * it once at mount through virtua's `createListLayout`, so the stub
     * records its sizes array where a test can read what the mount laid out
     * with.
     */
    cache?: [number[], number?];
    /**
     * How the real list identifies a row, which THIS STUB HAS TO HONOUR.
     *
     * Keyed by position, the stub reuses a row's DOM through a change of
     * identity - so a test asserting what a row keeps across an update passes
     * here and fails in a browser, which is exactly what a blind pin looks
     * like.
     */
    getKey?: (row: unknown) => string;
    /**
     * Where the real list lands per-item attributes, which THIS STUB HAS TO
     * HONOUR for the same reason as `getKey`: a column marking an item
     * through the list reaches no test a stub drops the call for.
     */
    itemProps?: (payload: { item: unknown; index: number }) => Record<string, unknown> | undefined;
    onscroll?: (offset: number) => void;
    children?: Snippet<[unknown]>;
  } = $props();

  /**
   * Whether THIS mount failed to measure its viewport, as `virtua`'s does when
   * its ResizeObserver never reports (#2825): mounted with rows, drawing none,
   * and reporting no viewport until something forces a fresh mount.
   */
  const mount = gate.mounts;
  const unmeasured = mount < gate.misses;
  /**
   * Whether THIS mount drew no rows while reporting its viewport, which is the
   * other shape of the same black column: `virtua` freezes its range while a
   * parked scroll correction waits for a scroll it cannot make.
   */
  const rangeStuck = mount < gate.rangeMisses;
  gate.mounts += 1;
  if (unmeasured && Number.isFinite(gate.misses)) gate.misses -= 1;
  if (rangeStuck && Number.isFinite(gate.rangeMisses)) gate.rangeMisses -= 1;

  // The real list reads its cache once at mount (virtua's `createListLayout`),
  // so this records exactly the seed this mount laid out with.
  onMount(() => {
    caches.push({
      sizes: cache?.[0] ?? null,
      defaultSize: cache?.[1] ?? null,
    });
  });

  // A replacement seed a parent hands after mount. Reading `cache` in an
  // effect tracks the prop, so a column that rebuilds the seed on a publish
  // lands a fresh array here.
  let seedSeen = false;
  let seedShown: unknown = null;
  $effect(() => {
    if (!seedSeen) {
      seedSeen = true;
      seedShown = cache;
      return;
    }
    if (cache === seedShown) return;
    seedShown = cache;
    cacheChanges.push(cache);
  });

  /** What a row is keyed by: the list's own keyer, or its position without one. */
  function keyOf(row: unknown, at: number): string {
    return getKey === undefined ? `${at}` : getKey(row);
  }

  /**
   * The rows that have REPORTED their height, which is what the real list
   * keys its hidden base on: an item is `visibility: hidden` until its
   * `ResizeObserver` delivers a size, and visible from then on. A test
   * measures with `resized()`, so a row added afterwards is the genuinely
   * unmeasured one.
   */
  const measured = new SvelteSet<string>();

  /**
   * An item's style as virtua 0.52.9's `ListItem` lands it: its own record
   * first - an unmeasured row is `visibility: hidden` - and the item's style
   * merged after it, then the pair stringified. **The order is the point**:
   * a column overrides a base property only by riding after it, so a stub
   * that dropped the base would pass a column that overrides nothing.
   */
  function cssOf(base: Record<string, string>, style: unknown): string {
    const merged: Record<string, string> = { ...base };
    if (style !== null && typeof style === 'object') {
      for (const [name, value] of Object.entries(style)) {
        if (value !== null && value !== undefined) merged[name] = String(value);
      }
    }
    return Object.entries(merged)
      .map(([name, value]) => `${name}:${value}`)
      .join(';');
  }

  // Where virtua reads it: before the DOM updates, on the change itself - and
  // only when the count moved, since that is the one moment virtua consults it.
  // **The comparison is against the module's last record**, so the gate holds
  // for one list at a time; a test drawing two would read the other's count.
  $effect.pre(() => {
    const length = data.length;
    if (records.at(-1)?.length === length) return;
    records.push({ length, shift });
  });

  // The items the column wants kept mounted, as it hands them over: a test
  // reads what a crossing asked for here. Compared by content, because the
  // column hands a fresh array every time it renders.
  $effect.pre(() => {
    const key = JSON.stringify(keepMounted ?? null);
    if (keptMounted.at(-1) === key) return;
    keptMounted.push(key);
  });

  /**
   * The row at an offset, as `virtua` answers it.
   *
   * The stub performs no layout, so a row's place is its share of the height:
   * enough for a column that asks which row its top edge rests on.
   */
  export function findItemIndex(offset: number): number {
    const total = element.height;
    const rows = data.length;
    if (total <= 0 || rows === 0) return 0;
    const at = Math.floor((offset / total) * rows);
    return Math.min(rows - 1, Math.max(0, at));
  }

  export function getScrollOffset(): number {
    return element.offset;
  }

  export function getScrollSize(): number {
    return reported.size;
  }

  export function getViewportSize(): number {
    return unmeasured ? 0 : reported.viewport;
  }

  /**
   * Whole pixels, as a browser reports both of the element's sizes.
   *
   * Floored here, which agrees with both engines on whole values; their
   * reported sizes round to NEAREST on fractional ones, so `Math.round` is
   * the faithful pair - nothing rests on the difference today.
   */
  const elementHeight = (): number => Math.floor(element.height);
  const elementViewport = (): number => Math.floor(element.viewport);

  /**
   * The element the column scrolls, made to behave like a scroll container.
   *
   * **jsdom performs no layout, so this is the layout the column's pin needs.**
   * The element reports the size the test gave it and clamps what it is asked
   * for, exactly as a browser clamps a scroll: the column pins the foot by
   * asking for `scrollHeight`, and what it LANDS on is the foot.
   */
  function container(node: HTMLElement): () => void {
    Object.defineProperty(node, 'scrollHeight', {
      configurable: true,
      get: () => {
        // Counted, not cached: the column's whole #1710 saving is the read it
        // does not make, and this is the only place that can see one.
        layout.reads += 1;
        return elementHeight();
      },
    });
    // The container's committed height, which a column reads to tell a drawn
    // row from a reserved slot: read LIVE, so a test sets it after the mount.
    Object.defineProperty(node, 'offsetHeight', {
      configurable: true,
      get: () => boxes.container,
    });
    Object.defineProperty(node, 'clientHeight', {
      configurable: true,
      get: elementViewport,
    });
    // The width the column reads to tell a scrollbar press from one on the
    // content: the scrollbar strip sits past `clientWidth`, and jsdom reports
    // `offsetX` as `clientX`, so a test sets `element.width` and dispatches.
    Object.defineProperty(node, 'clientWidth', {
      configurable: true,
      get: () => element.width,
    });
    Object.defineProperty(node, 'scrollTop', {
      configurable: true,
      get: () => element.offset,
      set: (asked: number) => {
        const before = element.offset;
        const landed = Math.max(0, Math.min(asked, elementHeight() - elementViewport()));
        // **A real browser quantises the offset it lands on**, so a write at a
        // fractional target can read back short of it. Off unless a test opts
        // in with `quantised`, because the exact double is easier to reason
        // with everywhere else.
        const placed =
          element.quantise > 0 ? Math.round(landed / element.quantise) * element.quantise : landed;
        pins.push({ asked, landed: placed });
        element.offset = placed;
        // **A write that moved comes back as the event a browser fires, a
        // moment later** - never synchronously, or the column would read the
        // echo before the token it arms from the write's own read-back.
        //
        // One echo per moved write, where a browser coalesces same-task writes
        // into one event carrying the final value: benign for everything here,
        // and a later test that writes twice in a task wants the coalescing
        // before it can trust the token against the second write.
        if (placed !== before) {
          queueMicrotask(() => onscroll?.(placed));
        }
      },
    });
    return () => undefined;
  }

  /**
   * One item's own box, as the list has it: the offset it was placed at and
   * the height it drew.
   *
   * Live getters over the test's model, like the rows' rects: a test sets the
   * numbers after the mount and the next read sees them.
   */
  function itemBox(at: number, key: string): (node: HTMLElement) => () => void {
    return (node: HTMLElement) => {
      Object.defineProperty(node, 'offsetTop', {
        configurable: true,
        get: () => boxes.items[at]?.top ?? 0,
      });
      Object.defineProperty(node, 'offsetHeight', {
        configurable: true,
        get: () => boxes.items[at]?.height ?? 0,
      });
      // The item's own report: any measured entry the test delivers marks it
      // measured, as the real list's observer does - and its height is what
      // `getCache` hands back, which is how a test says a report landed.
      const observer = new ResizeObserver((entries) => {
        measured.add(key);
        const height = entries[0]?.contentRect.height;
        if (height !== undefined && height > 0) reportedSizes[at] = height;
      });
      observer.observe(node);
      return () => observer.disconnect();
    };
  }

  /**
   * What each item has reported, by index, as the real list's cache keeps it.
   *
   * `-1` is a slot the list has not measured, which is the one a seed must not
   * hand back to the estimate.
   */
  const reportedSizes: number[] = [];

  export function getCache(): [number[], number] {
    return [data.map((_, at) => reportedSizes[at] ?? -1), itemSize ?? 120];
  }

  /** Where the list is scrolled to, which a test drives the reader with. */
  export function scrolledTo(at: number, total: number, height: number): void {
    element.offset = at;
    reported.size = total;
    reported.viewport = height;
    onscroll?.(at);
  }

  /**
   * The list moving to an item, which the real one computes from its own
   * model. The stub draws every row, so the move only has to land where the
   * item's share of the height is - what a return needs is that the scroll
   * happened at all before the anchor's own restore reads the rows.
   */
  export function scrollToIndex(at: number, _options?: { align?: string }): void {
    moves.push({ at, align: _options?.align ?? null });
    const rows = data.length;
    if (rows === 0 || reported.size <= 0) return;
    const per = reported.size / rows;
    const target = Math.max(0, Math.min(at * per, reported.size - reported.viewport));
    element.offset = target;
    onscroll?.(target);
  }

  /**
   * A clamp the browser made with nobody scrolling.
   *
   * A window grown until the history fits leaves the reader at the very end
   * and fires no scroll event to say so, which is the case the follow's own
   * clamp re-arm exists for.
   */
  export function settled(at: number, total: number, height: number): void {
    element.offset = at;
    reported.size = total;
    reported.viewport = height;
  }

  // The column binds this component to a handle of its own, which a test
  // cannot reach; the module is the seam instead.
  const mine = { scrolledTo, settled };

  // **And the handle never outlives the effect.** A real list removes its
  // scroll listener when it is destroyed, in the same flush that removes the
  // node, so nothing may drive a column through a list that is gone - a seam
  // left registered would let a test call a callback the browser cannot
  // deliver. Registering inside the effect pairs it with that teardown: a list
  // unmounted before its first flush never registers at all. Cleared only
  // while the seam still holds THIS list, which covers one ordering and not
  // its mirror. Measured on svelte 5.57.1: `{#if}` and `{#key}` run the
  // departing teardown before the replacement registers, so each list clears
  // only its own handle and the guard is never reached. What reaches it is a
  // list departing while a DIFFERENT list holds the seam; the mirror - the
  // holder departing while a neighbour stays - still empties the seam with a
  // list on screen, and nothing in the app draws two lists at once.
  $effect(() => {
    register(mine);
    return () => {
      if (list() === mine) register(null);
    };
  });
</script>

<div class="conv" data-item-size={itemSize} {@attach container} {...rest}>
  {#each unmeasured || rangeStuck ? [] : data as row, at (keyOf(row, at))}
    {@const itemKey = keyOf(row, at)}
    {@const attrs = itemProps?.({ item: row, index: at }) ?? {}}
    <!-- The base class is the stub's own and every test's selector, so an
         item's class joins it rather than replacing it. The real list's item
         carries no base class, which is why this only matters here. The base
         STYLE is the real list's own too: an item it has not measured is
         hidden, and the item's style rides after that either way. -->
    <div
      {@attach itemBox(at, itemKey)}
      {...attrs}
      class="turn {attrs.class ?? ''}"
      style={cssOf(measured.has(itemKey) ? {} : { visibility: 'hidden' }, attrs.style)}
    >
      {@render children?.(row)}
    </div>
  {/each}
</div>
