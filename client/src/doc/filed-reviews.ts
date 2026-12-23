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

export function noteFiledReview(handoff: string, review: FiledDocumentReview): void {
  filedReviews.set(handoff, review);
}

export function filedReviewFor(handoff: string): FiledDocumentReview | null {
  return filedReviews.get(handoff) ?? null;
}

export function forgetFiledReview(handoff: string): void {
  filedReviews.delete(handoff);
}
