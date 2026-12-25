/**
 * The formatting helpers for ask and wait notices, and the route a
 * notification target names.
 *
 * A leaf: no imports from `notify.ts` or `platform/`, so the rule and both
 * platforms can reach it without a cycle.
 */

import { isSlot } from '../protocol';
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

/**
 * Where a notification's target opens: the seat's chat, or the project's
 * board for a decision wait - the row is answerable there, and the seat that
 * raised it may be gone.
 */
export function routeFrom(value: unknown): Route | null {
  if (!isSlot(value)) return null;
  if ((value as SessionSlot & { board?: unknown }).board === true) {
    return { name: 'board', org: value.org, project: value.project };
  }
  return {
    name: 'session',
    slot: { org: value.org, project: value.project, label: value.label },
  };
}
