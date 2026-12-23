/**
 * One shared filing path for a document's unsent drafts, used by the viewer
 * and the dock's Approve: submit the drafts as one review, clear them, send
 * the review-ready line and answer with the review.
 */

import { echoes } from '../chat/echoes.svelte';
import { boxKey } from '../composer/box.svelte';
import { submitCommand } from '../review/write';
import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import { mintPromptId } from '../wire/ids';
import { clearDrafts, type DocDraft } from './comments';

/** Why a command was refused, as a sentence: the socket rejects with the
 *  server's own string; anything else is spoken as itself. */
function reasonOf(why: unknown): string {
  if (typeof why === 'string' && why !== '') return why;
  if (why instanceof Error) return why.message;
  return String(why);
}

export interface FiledDocumentReview {
  reviewId: string | null;
  number: number | null;
}

export type DocumentFiling = { ok: true; review: FiledDocumentReview } | { ok: false; why: string };

export async function fileDocumentDrafts(
  connection: Pick<Connection, 'dispatch'>,
  slot: SessionSlot,
  scope: string,
  drafts: DocDraft[],
  summary: string | null,
): Promise<DocumentFiling> {
  const ids = drafts.map((draft) => draft.id);
  let filed: unknown;
  try {
    filed = await connection.dispatch(submitCommand(slot, scope, ids, summary), slot);
  } catch (why) {
    return { ok: false, why: reasonOf(why) };
  }
  if (typeof filed === 'string') return { ok: false, why: filed };
  if (filed === null || filed === undefined) {
    return { ok: false, why: 'the review could not be filed' };
  }
  const held = filed as { id?: unknown; number?: unknown };
  const review: FiledDocumentReview = {
    reviewId: typeof held.id === 'string' ? held.id : null,
    number: typeof held.number === 'number' ? held.number : null,
  };
  clearDrafts(scope, ids);
  if (review.number !== null) {
    try {
      const uuid = mintPromptId();
      echoes.remember(boxKey(slot), uuid);
      void connection.dispatch(
        {
          prompt_under: {
            key: slot,
            text: `Review #${review.number} ready on the document - scope ${scope}. Read it back under that scope.`,
            attachments: [],
            uuid,
            source: 'you',
          },
        },
        slot,
      );
    } catch {
      // The review is filed either way; a nudge that could not leave is the
      // reader's own line missing, never a lost review.
    }
  }
  return { ok: true, review };
}
