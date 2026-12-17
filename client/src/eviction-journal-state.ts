/**
 * The bounded live replay buffers' overflow count per connection.
 *
 * Kept apart from the journal's own functions so the test-side inspection
 * helper (`eviction-journal.testing.ts`) can read it without the production
 * module exporting a test-only accessor. Nothing here decides a journal
 * eviction; `eviction-journal.ts` owns those rules.
 */

/**
 * How many frames `pushCapped` dropped on each connection. Only `pushCapped`'s
 * own evictions count: carry-row and released-row slices, and `openJournal`'s
 * truncation of carried frames, are not counted or reported here.
 */
export const DROPPED = new WeakMap<object, number>();
