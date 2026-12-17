import type { Ask } from './wire';

/**
 * The mark one ask kind wears everywhere it is drawn: the Dock's folded bar
 * and the live row's chip. **One map, so the two surfaces cannot drift** -
 * a kind that gains a mark here gains it on both, and a kind added to
 * `Ask` fails to compile until it has one.
 *
 * Each value is a sprite id without its `i-` prefix; `Sprite.test.ts` pins
 * every one to the client's sprite.
 */
export const ASK_MARKS: Record<Ask['kind'], string> = {
  question: 'question',
  permission: 'warning',
  slack_draft: 'plane',
  browser_hand_off: 'bell',
  terminal_hand_off: 'square-terminal',
  document_hand_off: 'file',
  settings_write: 'settings',
  vault: 'decide',
  vault_batch: 'decide',
};
