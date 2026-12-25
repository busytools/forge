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

/**
 * One filing on the wire for a scope: the draft ids it carries and its
 * outcome. **The drafts are module-wide, so the guard that keeps a second
 * press or a remounted dock from filing them again must be too**: per-ask
 * answer state resets when an ask changes, while the drafts the first press
 * is filing are still in the store until that dispatch resolves.
 */
interface RunningFiling {
  ids: string[];
  done: Promise<DocumentFiling>;
}

const running = new Map<string, RunningFiling[]>();

/** Reset the in-flight map: tests reuse scopes across cases, and a gated
 *  dispatch left unresolved must not answer the next case. */
export function resetFilings(): void {
  running.clear();
}

/** The drafts whose id no filing already on the wire for this scope covers. */
export function uncoveredDrafts(scope: string, drafts: DocDraft[]): DocDraft[] {
  const covered = new Set((running.get(scope) ?? []).flatMap((entry) => entry.ids));
  return drafts.filter((draft) => !covered.has(draft.id));
}

export function fileDocumentDrafts(
  connection: Pick<Connection, 'dispatch'>,
  slot: SessionSlot,
  scope: string,
  drafts: DocDraft[],
  summary: string | null,
): Promise<DocumentFiling> {
  const ids = drafts.map((draft) => draft.id);
  if (ids.length === 0)
    return Promise.resolve({ ok: true, review: { reviewId: null, number: null } });
  const fresh = uncoveredDrafts(scope, drafts);
  let dispatchIds = ids;
  if (fresh.length > 0) {
    dispatchIds = fresh.map((draft) => draft.id);
  } else {
    // Every draft this press names is already on the wire: join the filings
    // that carry them instead of sending the same ids again. A press whose
    // ids span two rounds waits for both, and a failure from either is the
    // press's answer rather than another round's success.
    const covering = (running.get(scope) ?? []).filter((entry) =>
      ids.some((id) => entry.ids.includes(id)),
    );
    const only = covering[0];
    if (covering.length === 1 && only !== undefined) return only.done;
    if (covering.length > 1) {
      return Promise.all(covering.map((entry) => entry.done)).then((results) => {
        let latest: DocumentFiling = { ok: false, why: 'the review could not be filed' };
        for (const result of results) {
          if (!result.ok) return result;
          latest = result;
        }
        return latest;
      });
    }
  }
  const inFlight = running.get(scope) ?? [];
  const entry: RunningFiling = {
    ids: dispatchIds,
    done: fileOne(connection, slot, scope, dispatchIds, summary),
  };
  running.set(scope, [...inFlight, entry]);
  const settle = (): void => {
    const held = running.get(scope);
    if (held !== undefined) {
      const left = held.filter((other) => other !== entry);
      if (left.length === 0) running.delete(scope);
      else running.set(scope, left);
    }
  };
  // Remove the entry however the filing settles, and return the filing's own
  // promise rather than wrapping it in an async await: a wrapper delays the
  // caller's continuation behind it, which left the page's draft-version tick
  // to land after the render that should already show the cleared drafts.
  void entry.done.then(settle, settle);
  return entry.done;
}

async function fileOne(
  connection: Pick<Connection, 'dispatch'>,
  slot: SessionSlot,
  scope: string,
  ids: string[],
  summary: string | null,
): Promise<DocumentFiling> {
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
