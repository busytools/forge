/**
 * Where an unsent HTML/SVG draft draws against the rendered document.
 *
 * **A draft is anchored like a thread and placed the same way.** Its captured
 * `line` is only the ordinal it was written on; a revision can move the target
 * or remove it, so the badge, rail card and highlight follow the same
 * key-then-quote scoring placed threads use rather than the captured ordinal.
 */

import { reviewThreadFrom } from '../session/wire';
import { docThread, type DocDraft } from './comments';
import { placeHtmlThreads } from './html';
import type { HtmlTarget } from './html-types';

/** One draft where the current rendered document lets it draw. */
export interface DocDraftPlacement {
  draft: DocDraft;
  /** The target it lands on now, or null when it has nowhere to draw. */
  ordinal: number | null;
  /** The target it was written on, when placement moved it. */
  movedFrom: number | null;
  /** Its anchor no longer matches this version cleanly. */
  stale: boolean;
  /** Why it has nowhere to draw, when `ordinal` is null. */
  why: string | null;
}

/**
 * Places each HTML/SVG draft against `targets`, key first and then the
 * scored quote, through the same `placeHtmlThreads` the filed threads use.
 */
export function placeHtmlDrafts(
  drafts: readonly DocDraft[],
  targets: readonly HtmlTarget[],
  path: string,
): DocDraftPlacement[] {
  const htmlDrafts = drafts.filter((draft) => draft.html !== undefined);
  const byId = new Map(htmlDrafts.map((draft) => [draft.id, draft]));
  const records = htmlDrafts.map((draft) => reviewThreadFrom(docThread(draft, path)));
  const placed: DocDraftPlacement[] = [];
  for (const spot of placeHtmlThreads(records, targets)) {
    const draft = byId.get(spot.thread.id);
    if (draft === undefined) continue;
    placed.push({
      draft,
      ordinal: spot.ordinal,
      movedFrom: spot.movedFrom,
      stale: spot.stale,
      why: spot.why === '' ? null : spot.why,
    });
  }
  return placed;
}
