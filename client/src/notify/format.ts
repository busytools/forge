/**
 * The formatting helpers for ask and wait notices, and the route a
 * notification target names.
 *
 * A leaf: no imports from `notify.ts` or `platform/`, so the rule and both
 * platforms can reach it without a cycle.
 */

import type { Route } from '../routes';
import type { PendingKind } from '../wire/home';
import type { SessionSlot } from '../wire/types';

/**
 * The body an OS notification carries for each ask kind.
 *
 * **A record, not a chain of ternaries**: a new wire kind is a compile error
 * until the notification has words for it, rather than falling through to
 * whatever the last arm said. Shorter than a row's line because the
 * notification has no room for a sentence.
 */
export const ASK_WORDS: Record<PendingKind, string> = {
  question: 'a question is waiting',
  permission: 'a permission prompt is waiting',
  slack_draft: 'a Slack draft is waiting',
  browser_hand_off: 'the browser hand-off is waiting',
  terminal_hand_off: 'a terminal hand-off is waiting',
  document_hand_off: 'a document hand-off is waiting',
  settings_write: 'a settings write is waiting',
  vault: 'a vault call is waiting',
};

/** One ask as the OS shows it. */
export function askWords(notice: { slot: SessionSlot; kind: PendingKind }): {
  title: string;
  body: string;
} {
  const { project, label } = notice.slot;
  const seat = label === 'orchestrator' ? project : `${project} \u{b7} ${label}`;
  const body = ASK_WORDS[notice.kind];
  return { title: `forge \u{b7} ${seat}`, body };
}

/** One decision wait as the OS shows it. */
export function waitWords(notice: { slot: SessionSlot; words: string; more: number }): {
  title: string;
  body: string;
} {
  const { project, label } = notice.slot;
  const seat = label === 'orchestrator' ? project : `${project} \u{b7} ${label}`;
  const others = notice.more === 0 ? '' : ` (and ${notice.more} more)`;
  return { title: `forge \u{b7} ${seat}`, body: `${notice.words}${others}` };
}

/** A seat as the shell's event carries it, or `null` when it is not one. */
function slotFrom(value: unknown): SessionSlot | null {
  if (typeof value !== 'object' || value === null) return null;
  const held = value as Record<string, unknown>;
  if (
    typeof held['org'] !== 'string' ||
    typeof held['project'] !== 'string' ||
    typeof held['label'] !== 'string'
  ) {
    return null;
  }
  return { org: held['org'], project: held['project'], label: held['label'] };
}

/**
 * Where a notification's target opens: the seat's chat, or the project's
 * board for a decision wait - the row is answerable there, and the seat that
 * raised it may be gone.
 */
export function routeFrom(value: unknown): Route | null {
  const slot = slotFrom(value);
  if (slot === null) return null;
  if ((value as Record<string, unknown>)['board'] === true) {
    return { name: 'board', org: slot.org, project: slot.project };
  }
  return { name: 'session', slot };
}
