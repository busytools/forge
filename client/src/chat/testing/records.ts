/**
 * What the list was handed, in the order it was handed it.
 *
 * A module rather than a prop, because the stub is a component and the test
 * that reads this is not: this is the seam between them, and it is the whole
 * instrument - the compensation is a prop virtua reads once, at the moment the
 * row count changes, so what has to be observed is that pair.
 */
interface Handed {
  /** How many rows the list held when it was given this. */
  length: number;
  /** Whether it was told to hold its place from the end. */
  shift: boolean;
}

export const records: Handed[] = [];

/**
 * The items the list was told to keep mounted, as the JSON the prop carried.
 *
 * **A crossing's seed mounts every part it seeds**, because a part outside the
 * drawn window reports no height and would keep the list's estimate for it -
 * the estimate that is the whole reason a crossing moves the scroll.
 */
export const keptMounted: string[] = [];

/** One list mount's cache seed: the per-row sizes and the default size. */
export interface CacheSeed {
  /** Sizes in row order, `-1` where the row was never measured; null for no cache. */
  sizes: number[] | null;
  /** The estimate unmeasured rows are seeded with; null when no cache was handed. */
  defaultSize: number | null;
}

/**
 * The cache seed each list mount was handed, by the order it mounted.
 *
 * **`null` fields for a mount handed no cache.** The real list reads `cache`
 * once at mount (virtua's `createListLayout(data.length, itemSize, cache)`),
 * so what a mount was given is the whole of the seed it lays out with: the
 * sizes array in row order and the default size beside it.
 */
export const caches: CacheSeed[] = [];

/**
 * Every replacement cache seed a mounted list was handed after its mount seed.
 *
 * `virtua` reads `cache` once at mount, so a column that builds the seed once
 * per mount keeps handing the same array; an entry here means the column
 * rebuilt the seed on a publish.
 */
export const cacheChanges: unknown[] = [];

/**
 * One scroll the column asked the list for.
 *
 * The follow is a decision about the reader's place rather than a prop, so the
 * only thing a test can hold it by is the calls the column makes.
 */
interface Pin {
  /** The offset the column asked for. */
  asked: number;
  /** Where the clamp left the reader, which is the foot when it asked for it. */
  landed: number;
}

export const pins: Pin[] = [];

/** Every pin the last-mounted column has asked for. */
export function pinned(): Pin[] {
  return pins;
}

/**
 * One move to an ITEM the column asked the list for.
 *
 * Kept apart from `pins`, which are offsets into the scroll element: the row a
 * return restores may be outside the drawn window, and a move to its turn is
 * what draws it - jsdom has no window, so the call is the observable.
 */
export interface ListMove {
  /** The item index the list was asked to land on. */
  at: number;
  align: string | null;
}

export const moves: ListMove[] = [];

/** Every item move the last-mounted column has asked for. */
export function moved(): ListMove[] {
  return moves;
}

/**
 * The element's own getting and setting, counted.
 *
 * jsdom measures no layout, so the only way the column's READ cost is
 * observable here is by counting the reads themselves - which is what
 * issue #1710's echo half is: a layout read the column does not make for its
 * own pin's event. `reads` counts `scrollHeight` hits on the stub's element.
 */
export const layout = { reads: 0 };

export function clear(): void {
  records.length = 0;
  keptMounted.length = 0;
  caches.length = 0;
  cacheChanges.length = 0;
  pins.length = 0;
  moves.length = 0;
  layout.reads = 0;
  boxes.container = 0;
  boxes.items = [];
  element.quantise = 0;
  gate.misses = 0;
  gate.rangeMisses = 0;
  gate.mounts = 0;
}

/**
 * Whether a list mount measured its own viewport, which is the gate a mounted
 * conversation can die on (the re-measure is #2830's).
 *
 * `virtua` renders no item until its ResizeObserver reports the viewport, so a
 * mount whose delivery never lands is a mounted list drawing zero rows while
 * the store holds turns. `misses` is how many upcoming mounts miss it;
 * `Infinity` makes every mount miss, which is what pins the column's bound.
 *
 * **A measured viewport is not a drawn row** (measured 2026-11-04).
 * `virtua` freezes its range while a scroll correction is parked, and one it
 * cannot scroll to is never cleared - so a mount can report a healthy viewport
 * and draw nothing. `rangeMisses` is that mount; the two failures are separate
 * facts, and a mount can draw no rows having measured.
 */
export const gate = { misses: 0, rangeMisses: 0, mounts: 0 };

/** Make the next list mount miss its viewport measurement, as #2825's did. */
export function stuckOnce(): void {
  gate.misses = 1;
  gate.mounts = 0;
}

/** Make every list mount miss it, so a re-measure that loops can be counted. */
export function stuckEveryMount(): void {
  gate.misses = Number.POSITIVE_INFINITY;
  gate.mounts = 0;
}

/**
 * Make the next list mount draw no rows while reporting its viewport: the
 * frozen range `virtua` leaves when a parked scroll correction can never be
 * applied, which leaves the column black over turns it holds.
 */
export function stuckRangeOnce(): void {
  gate.rangeMisses = 1;
  gate.mounts = 0;
}

/** The last pair the list was handed. */
export function last(): Handed | undefined {
  return records[records.length - 1];
}

/** The first pair at which the list held more rows than at the one before it. */
export function firstGrowth(): Handed | undefined {
  for (let at = 1; at < records.length; at += 1) {
    const before = records[at - 1];
    const now = records[at];
    if (before !== undefined && now !== undefined && now.length > before.length) return now;
  }
  return undefined;
}

/** What the stub can be told to do once it is mounted. */
interface ListHandle {
  /** Where the reader scrolled to, which is what drives the column. */
  scrolledTo(at: number, total: number, height: number): void;
  /** A clamp the browser made with nobody scrolling. */
  settled(at: number, total: number, height: number): void;
}

/**
 * What the list itself REPORTS: its model, which lags the element below.
 *
 * Read through the handle's `getScrollSize`, which is where the column's foot
 * pin asks how much content the list has measured. It is kept, with the size
 * getters, because that is the surface a real `virtua` list exposes; `element`
 * is the half the browser reports.
 */
export const reported = { size: 0, viewport: 0 };

/**
 * What the ELEMENT reports: where the reader is, and its own size.
 *
 * The browser clamps the scroll on the element, so this is the only side the
 * column may decide the foot from.
 */
export const element = { offset: 0, height: 0, viewport: 0, width: 0, quantise: 0 };

/**
 * A list that has MEASURED, with the reader at its start.
 *
 * A list has measured its rows before a column asks it anything, and a test
 * that could only hand it a size once it was mounted could not say what the
 * column does with the first page: the landing's own pin would read a list of
 * no height. Set it before the mount and the landing sees what a real one
 * would. The report and the element agree here; the divergence is a test's own
 * to introduce with `setElement`.
 */
export function setMeasured(total: number, height: number): void {
  reported.size = total;
  reported.viewport = height;
  element.height = total;
  element.viewport = height;
  element.offset = 0;
}

/**
 * The list's own BOXES, which is what a column reads to tell a drawn row from
 * a reserved slot: the container's height it has committed to, and each item's
 * placed offset and drawn height.
 *
 * jsdom performs no layout, so a real list's boxes are absent there and every
 * read comes back zero - the one shape in which a reserved slot and a drawn
 * row are indistinguishable. `boxes` is how a test says which is which: the
 * stub's items and container report these numbers instead, read live, exactly
 * as `layOut` does for the rows' rects.
 */
export const boxes: { container: number; items: { top: number; height: number }[] } = {
  container: 0,
  items: [],
};

/** Set what the container and its items measure, cleared with the suite's records. */
export function measured(container: number, items: { top: number; height: number }[]): void {
  boxes.container = container;
  boxes.items = items;
}

/** What the element reports, when the list's model is to read differently. */
export function setElement(height: number, viewport: number): void {
  element.height = height;
  element.viewport = viewport;
}

/**
 * The grid a real browser rounds a scroll offset onto, in pixels.
 *
 * **Chromium rounds `scrollTop` to the nearest half pixel**, so a pin written
 * at a fractional offset reads back a little above or below what was asked.
 * The stub stores doubles exactly, which is why a test has to opt into the
 * quantisation to see it.
 */
export function quantised(step: number): void {
  element.quantise = step;
}

/** The list catching up on a measurement the browser already counted. */
export function setModel(total: number): void {
  reported.size = total;
}

let mounted: ListHandle | null = null;

export function register(handle: ListHandle | null): void {
  mounted = handle;
}

/** The list the last-mounted column is drawing into. */
export function list(): ListHandle | null {
  return mounted;
}
