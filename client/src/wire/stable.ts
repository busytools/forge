/**
 * The narrowed value one raw record was last read into.
 *
 * **A patch replaces only the entries it names** (`wire/patch.ts`), so every
 * untouched entry, list and field in a store's record is the same object it
 * was after the last application. Narrowing a raw value through this keeps
 * that identity in the narrowed tree: a patch that moved one row hands the
 * page one new row to draw, rather than handing every derived value a new
 * object and re-rendering the document for a record that did not move.
 *
 * **Keyed by the raw value, so it grows with the records the store still
 * holds.** A record the store drops takes its entries with it, and the
 * `WeakMap` entry goes with them.
 *
 * A value that is not an object cannot be a key and is built every time; a
 * builder with such a value should answer its own constant when it means the
 * same thing every time.
 */

const NARROWED = new WeakMap<object, unknown>();

/**
 * Point a raw value at the draw a page kept.
 *
 * **A content-equal read keeps the drawn tree, but the narrowing has just
 * built a fresh one from the read's own objects** (`wire/home.ts`'s
 * `rebindHome`). Without this, the next patch's untouched entries narrow into
 * that fresh tree rather than into the drawn one, and the page pays a rebuild
 * for rows that did not move.
 */
export function bind(raw: unknown, value: unknown): void {
  if (typeof raw !== 'object' || raw === null) return;
  NARROWED.set(raw, value);
}

export function stable<T>(raw: unknown, build: () => T): T {
  if (typeof raw !== 'object' || raw === null) return build();
  const held = NARROWED.get(raw);
  if (held !== undefined) return held as T;
  const next = build();
  NARROWED.set(raw, next);
  return next;
}
