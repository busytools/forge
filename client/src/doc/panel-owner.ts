/**
 * Live ownership of the document viewer's narrow-panel history entry.
 *
 * The entry carries a per-open token beside the panel marker: a reload while
 * the panel entry is current leaves the marker in history with no panel open,
 * and reopening pushes a second marked entry over the first. The token tells
 * each open's entry apart, and `isLiveDocPanelState` names the one the panel
 * on screen currently owns, so the shell steps over only stale entries.
 */
import { DOC_PANEL_TOKEN, isDocPanelState } from '../routes';

let liveToken: string | null = null;

/** A fresh token for one panel entry, unique across reloads. */
export function mintDocPanelToken(): string {
  const web = globalThis.crypto;
  if (typeof web?.randomUUID === 'function') return web.randomUUID();
  if (typeof web?.getRandomValues === 'function') {
    const bytes = new Uint8Array(16);
    web.getRandomValues(bytes);
    return Array.from(bytes, (byte) => byte.toString(16).padStart(2, '0')).join('');
  }
  return `${Date.now().toString(16)}-${Math.random().toString(16).slice(2)}`;
}

/** Record the panel entry the mounted viewer currently owns, or clear it. */
export function setLiveDocPanelToken(token: string | null): void {
  liveToken = token;
}

/** Whether `state` is the panel entry carrying `token`. */
export function isOwnDocPanelState(state: unknown, token: string | null): boolean {
  if (token === null || !isDocPanelState(state)) return false;
  return (state as Record<string, unknown>)[DOC_PANEL_TOKEN] === token;
}

/** Whether `state` is the entry the currently open panel owns. */
export function isLiveDocPanelState(state: unknown): boolean {
  return isOwnDocPanelState(state, liveToken);
}
