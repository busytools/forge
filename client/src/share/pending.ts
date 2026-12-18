/**
 * The share the app was opened with, waiting for the sheet to draw it.
 *
 * **Two doors, one payload.** A cold start's share is the activity's launch
 * intent, which the page asks for once on mount; a share into a running app
 * arrives as the shell's `client://share` event. Both carry the same files,
 * so the sheet has one reader.
 *
 * A share that carries no files is still an answer: the sheet draws the
 * reason rather than opening on nothing.
 */

import { get, writable } from 'svelte/store';

import { platform } from '../platform';
import { currentRoute, goTo } from '../routes';
import type { Shared } from './upload';

export { shareOf } from './wire';
export type { Shared } from './upload';

/** The files a share handed this app, or `null` when none is waiting. */
export const pendingShare = writable<Shared | null>(null);

/**
 * Whether a payload is a share worth opening the sheet for.
 *
 * **A payload with neither files nor a reason is not one**: the Kotlin half
 * answers an empty payload for every launch that shared nothing, and opening
 * the sheet on that would put a dead page in front of every cold start.
 */
export function worthOpening(shared: Shared): boolean {
  // **A share of nothing is still a share**: the sheet opens to say it
  // carried no file, rather than the launch passing for one that shared
  // nothing at all. **Words alone are a share**: they open the sheet to be
  // sent as the prompt they are.
  return shared.files.length > 0 || shared.error !== null || shared.empty || shared.text !== null;
}

/**
 * The share this launch came from, asked for before the page's first draw.
 *
 * `true` means a share is waiting and the caller moves the reader to the
 * sheet; `false` is every launch that shared nothing, the desktop included.
 */
export async function launchShare(): Promise<boolean> {
  try {
    const shared = await platform().shareTake();
    if (shared === null || !worthOpening(shared)) return false;
    pendingShare.set(shared);
    return true;
  } catch (why) {
    // A launch whose share cannot be read is still a launch: the page opens
    // where it always did rather than holding on a command.
    console.warn('the share this launch came from could not be read', why);
    return false;
  }
}

/**
 * A share into an app that is already running.
 *
 * The shell pushes it; the sheet opens over whatever the reader was on, and
 * Back closes it (the route is a history entry like every other page).
 */
export function watchShares(): Promise<() => void> {
  return Promise.resolve(
    platform().onShare((shared) => {
      if (!worthOpening(shared)) return;
      pendingShare.set(shared);
      // **A share that arrives while the sheet is already open replaces it in
      // place**: the keyed sheet remounts on the store, and a second `/share`
      // entry would make the first Back stop on the page it already left.
      if (get(currentRoute).name === 'share') return;
      // **A share moves straight to the sheet**: the system handed forge a
      // file, so the move is not a page transition the reader chose and there
      // is no draft to ask about.
      goTo({ name: 'share' });
    }),
  );
}

/**
 * Tell the shell's share intake this page's listener is registered.
 *
 * **The shell's channel is not this listener**: it is up at plugin setup and
 * a push into a webview with no `listen` is dropped silently, so the Kotlin
 * half buffers a warm share until this arrives. Best-effort: a host without
 * the Android plugin answers nothing, and a share already buffered is
 * answered by the launch ask either way.
 */
export async function readyForShares(): Promise<void> {
  await platform().shareReady();
}
