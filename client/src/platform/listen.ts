/**
 * One shell listener whose stop may land before `listen` resolves.
 *
 * Stopping first sets `closed`, so a late registration is handed back the
 * moment it arrives; a failed registration is reported through `onError`.
 */

import { listen, type Event, type UnlistenFn } from '@tauri-apps/api/event';

export function listenUntilClosed(
  name: string,
  handler: (event: Event<unknown>) => void,
  onError: (why: unknown) => void,
): () => void {
  let closed = false;
  let stop: UnlistenFn | null = null;
  void listen<unknown>(name, handler)
    .then((off) => {
      if (closed) off();
      else stop = off;
    })
    .catch(onError);
  return () => {
    closed = true;
    stop?.();
  };
}
