/**
 * The clipboard a landing writes through, on every client the page runs on.
 *
 * **A landing is not a user activation.** The desktop's webview refuses an
 * async `navigator.clipboard.writeText` unless a gesture is under it, and a
 * take lands seconds after the stop press, so the shell writes through
 * Tauri's clipboard plugin instead. A browser page has no shell: an origin the
 * browser trusts (`https` or `localhost`) gets `navigator.clipboard`, and one
 * it does not gets a selection copied with `document.execCommand`.
 *
 * **Nothing is drawn on any path**, and no failure is the reader's to see: a
 * refused write costs only the copy, and it is logged at debug.
 */

import { platform } from './platform';

/** Write the landed words to the clipboard, silently. */
export async function copyToClipboard(text: string): Promise<void> {
  await platform().copyText(text);
}
