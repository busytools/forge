/**
 * The review each hand-off's filing landed, kept module-wide so a viewer, a
 * dock that unmounted mid-filing, or a page that answered after a refusal can
 * still name it.
 *
 * Lives apart from `comments.ts` so the session reducer can forget an entry
 * when the ask resolves without pulling the viewer's prose and review imports
 * into the apply path.
 */

import type { FiledDocumentReview } from './filing';

const filedReviews = new Map<string, FiledDocumentReview>();
/**
 * The ids already forgotten, newest last. Bounded so a long page life cannot
 * grow it without end; hand-off ids are never reused, so a filing that lands
 * after its ask resolved is dropped instead of resurrecting an entry nothing
 * would clear. Exported so the bound's test loops one past the cap rather
 * than a literal count coupled to it.
 */
export const FORGOTTEN_CAP = 64;
const forgotten = new Set<string>();

function rememberForgotten(handoff: string): void {
  forgotten.delete(handoff);
  forgotten.add(handoff);
  if (forgotten.size > FORGOTTEN_CAP) {
    const oldest = forgotten.values().next().value;
    if (oldest !== undefined) forgotten.delete(oldest);
  }
}

export function noteFiledReview(handoff: string, review: FiledDocumentReview): void {
  if (forgotten.has(handoff)) return;
  filedReviews.set(handoff, review);
}

export function filedReviewFor(handoff: string): FiledDocumentReview | null {
  if (forgotten.has(handoff)) return null;
  return filedReviews.get(handoff) ?? null;
}

export function forgetFiledReview(handoff: string): void {
  filedReviews.delete(handoff);
  rememberForgotten(handoff);
}

/** Reset the module state (the map and its tombstones): for tests, which
 *  reuse the same hand-off ids across cases. */
export function resetFiledReviews(): void {
  filedReviews.clear();
  forgotten.clear();
}
