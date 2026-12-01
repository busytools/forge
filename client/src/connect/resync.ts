/**
 * The return probe: what a page asks of the link when the person comes back.
 *
 * **A return re-reads nothing.** One socket connection multiplexes every
 * subscription as a stream: while it is open the deltas flow and the page
 * applies them, so a record the page holds is never older than the socket
 * that fed it, and a return that finds the socket open is owed nothing. A
 * link that died while the page slept answers nothing; the probe below is
 * what turns that into the deadline's reconnect, and the reconnect
 * re-subscribes everything held - the one whole read rule 32 allows there.
 *
 * **Only a return that left the screen counts.** A desktop focus change and a
 * glance at another window leave the document visible and probe nothing.
 */

import { observeForeground } from '../foreground';
import type { Connection } from '../socket';

/**
 * How long a hide must last before a return probes.
 *
 * **The same window is the dedupe**: two triggers naming one return - a
 * mobile `Resumed` beside the page's own `visibilitychange` - must not probe
 * twice, and anything inside this window is one return.
 */
export const RETURN_HIDE_MS = 2_000;

/**
 * Probe the link once, on a return.
 *
 * The open check first: a socket that is already down has nothing to probe,
 * and its reconnect is the connection's own business.
 */
export function resync(connection: Connection): void {
  if (connection.status() !== 'open') return;
  connection.probe();
}

/**
 * Watch for the person coming back, and probe once each time they do.
 *
 * Answers a function that stops watching. The shell's event is a promise (the
 * Tauri API is imported lazily so the web build never loads it), so a stop
 * that arrives before the listener resolves takes it back on resolution.
 */
export function watchReturn(connection: Connection): () => void {
  let stopped = false;
  let hiddenAt = typeof document !== 'undefined' && document.hidden ? Date.now() : null;
  let lastProbeAt = 0;
  const stops: (() => void)[] = [];

  const freshen = (): void => {
    if (stopped) return;
    const now = Date.now();
    // **A shell resume spends the hide**: a bare visible signal after it is
    // the same return, however long the dedupe window has been.
    hiddenAt = null;
    if (now - lastProbeAt < RETURN_HIDE_MS) return;
    lastProbeAt = now;
    resync(connection);
  };

  const visible = (): void => {
    if (document.hidden) {
      hiddenAt = Date.now();
      return;
    }
    const since = hiddenAt;
    hiddenAt = null;
    if (since === null || Date.now() - since < RETURN_HIDE_MS) return;
    freshen();
  };

  if (typeof document !== 'undefined') {
    document.addEventListener('visibilitychange', visible);
  }

  // **A mobile resume is its own signal.** Android's window focus is
  // unreliable (`asks.rs`), so the shell emits a resume the page listens for
  // - and a page reachable only from a shell must not load the Tauri API
  // where there is none.
  const stopForeground = observeForeground('return probe', freshen);
  if (stopForeground !== null) stops.push(stopForeground);

  return () => {
    stopped = true;
    if (typeof document !== 'undefined') {
      document.removeEventListener('visibilitychange', visible);
    }
    for (const stop of stops) stop();
    stops.length = 0;
  };
}
