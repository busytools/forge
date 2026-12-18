/**
 * The browser's two file doors for the server's browser: the page prompt the
 * `browser_file_dialog` frame asks for, and the Blob save a `browser_download`
 * offer reaches.
 *
 * The Tauri platform keeps the native dialog and save window; this is what a
 * page with no shell answers with.
 */

import type { BrowserDownloadWire, BrowserFileWire } from '../protocol';

/** The caps shared with `forge_primitives::browser`: one pick's total bytes. */
export const MAX_UPLOAD_BYTES = 8 * 1024 * 1024;
/** The cap shared with `forge_primitives::browser`: one pick's file count. */
export const MAX_UPLOAD_FILES = 16;

/** Base64 of one picked file's bytes, chunked so a large file stays off the stack. */
function toBase64(bytes: Uint8Array): string {
  let binary = '';
  const chunk = 0x8000;
  for (let at = 0; at < bytes.length; at += chunk) {
    binary += String.fromCharCode(...bytes.subarray(at, at + chunk));
  }
  return btoa(binary);
}

/** One file as the wire carries it. */
async function readPickedFile(file: File): Promise<BrowserFileWire> {
  const buffer = await file.arrayBuffer();
  return { name: file.name, data: toBase64(new Uint8Array(buffer)) };
}

/**
 * Finish the prompt currently open, if any.
 *
 * **One prompt is active per page.** The native picker and the server replace
 * an older dialog with a newer one; the superseded prompt answers `[]` and
 * leaves before the new overlay mounts.
 */
let supersedeActive: (() => void) | null = null;

/** The history-state key the open prompt owns, so Back closes the prompt. */
const PROMPT_ENTRY = 'forgeFilePrompt';

/** The current history entry's state, as an object this module can read. */
function heldState(): Record<string, unknown> {
  const held: unknown = history.state;
  return typeof held === 'object' && held !== null ? (held as Record<string, unknown>) : {};
}

/**
 * Ask the person for files in the page: an accessible modal with a Choose
 * button that opens a hidden file input from the gesture.
 *
 * Cancel, Escape and a dismissed picker answer `[]`; a selection over either
 * cap answers `[]` too, as a native cancel does. Focus moves to the dialog
 * and returns to where it was. A newer dialog supersedes an open prompt.
 *
 * **The prompt takes its own history entry.** Back while it is open pops
 * that entry and closes the prompt rather than lowering the browser takeover
 * beneath it; a closing takeover or an unmounting surface cancels it too.
 */
export function chooseFilesPrompt(options: {
  id: number;
  multiple: boolean;
}): Promise<BrowserFileWire[]> {
  if (typeof document === 'undefined') return Promise.resolve([]);
  supersedeActive?.();
  return new Promise((resolve) => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    let finished = false;
    const supersede = (): void => finish([], { keepEntry: true });
    // A superseded prompt hands its entry to its successor, so push one only
    // when the current entry is not already ours.
    if (heldState()[PROMPT_ENTRY] !== true) {
      history.pushState({ ...heldState(), [PROMPT_ENTRY]: true }, '', location.href);
    }

    const overlay = document.createElement('div');
    overlay.style.position = 'fixed';
    overlay.style.inset = '0';
    // **Above the browser takeover's bar and the palette.** The app sheet's
    // overlay scale tops out at `.takeover-bar` (60) and `.pal` (70); the
    // prompt must paint and hit-test above both to be usable mid-takeover.
    overlay.style.zIndex = '80';
    overlay.style.display = 'flex';
    overlay.style.alignItems = 'center';
    overlay.style.justifyContent = 'center';
    overlay.style.background = 'rgba(0, 0, 0, 0.45)';
    overlay.dataset['forgeFilePrompt'] = String(options.id);

    const dialog = document.createElement('div');
    dialog.setAttribute('role', 'dialog');
    dialog.setAttribute('aria-modal', 'true');
    dialog.setAttribute('aria-labelledby', 'forge-file-prompt-title');
    dialog.tabIndex = -1;
    dialog.style.background = 'var(--bg, #141414)';
    dialog.style.color = 'var(--ink, inherit)';
    dialog.style.border = '1px solid var(--line, #3a3a3a)';
    dialog.style.borderRadius = '12px';
    dialog.style.padding = '20px';
    dialog.style.maxWidth = '420px';
    dialog.style.width = 'min(420px, calc(100vw - 32px))';
    dialog.style.boxShadow = '0 18px 48px rgba(0, 0, 0, 0.45)';

    const title = document.createElement('h2');
    title.id = 'forge-file-prompt-title';
    title.textContent = 'the page is asking for a file';
    title.style.fontSize = '15px';
    title.style.fontWeight = '500';
    title.style.marginBottom = '12px';

    const actions = document.createElement('div');
    actions.style.display = 'flex';
    actions.style.justifyContent = 'flex-end';
    actions.style.gap = '8px';

    const coarse =
      typeof window !== 'undefined' && typeof window.matchMedia === 'function'
        ? window.matchMedia('(pointer: coarse)').matches
        : false;
    const dress = (button: HTMLButtonElement): void => {
      button.type = 'button';
      button.style.padding = '8px 14px';
      button.style.borderRadius = '8px';
      button.style.border = '1px solid var(--line, #3a3a3a)';
      button.style.background = 'var(--s3, transparent)';
      button.style.color = 'inherit';
      button.style.font = 'inherit';
      button.style.cursor = 'pointer';
      if (coarse) {
        button.style.minHeight = '44px';
        button.style.minWidth = '44px';
      }
    };

    const choose = document.createElement('button');
    choose.textContent = 'Choose';
    dress(choose);

    const cancel = document.createElement('button');
    cancel.textContent = 'Cancel';
    dress(cancel);

    const input = document.createElement('input');
    input.type = 'file';
    input.multiple = options.multiple;
    input.tabIndex = -1;
    input.style.display = 'none';
    input.addEventListener('change', () => {
      const files = Array.from(input.files ?? []);
      if (files.length === 0) {
        finish([]);
        return;
      }
      const total = files.reduce((sum, file) => sum + file.size, 0);
      if (files.length > MAX_UPLOAD_FILES || total > MAX_UPLOAD_BYTES) {
        finish([]);
        return;
      }
      void Promise.all(files.map(readPickedFile)).then(finish, () => finish([]));
    });
    input.addEventListener('cancel', () => finish([]));

    choose.addEventListener('click', () => input.click());
    cancel.addEventListener('click', () => finish([]));

    const onKeyDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        event.preventDefault();
        finish([]);
        return;
      }
      if (event.key !== 'Tab') return;
      // Trap focus between the two actions; the hidden input is no stop.
      const stops = [choose, cancel];
      const current = stops.indexOf(document.activeElement as HTMLButtonElement);
      const next = event.shiftKey
        ? current <= 0
          ? stops.length - 1
          : current - 1
        : (current + 1) % stops.length;
      const target = stops[next];
      if (target !== undefined) {
        event.preventDefault();
        target.focus();
      }
    };
    const onPop = (): void => finish([], { popped: true });
    const onLowered = (event: Event): void => {
      if ((event as CustomEvent<string>).detail !== 'lowered') return;
      finish([]);
    };
    const onCancel = (): void => finish([]);
    document.addEventListener('keydown', onKeyDown);
    window.addEventListener('popstate', onPop);
    window.addEventListener('forge-takeover', onLowered);
    window.addEventListener('forge-file-prompt-cancel', onCancel);

    actions.append(choose, cancel);
    dialog.append(title, actions, input);
    overlay.append(dialog);
    supersedeActive = supersede;
    document.body.append(overlay);
    dialog.focus();

    function finish(
      files: BrowserFileWire[],
      options: { keepEntry?: boolean; popped?: boolean } = {},
    ): void {
      if (finished) return;
      finished = true;
      if (supersedeActive === supersede) supersedeActive = null;
      document.removeEventListener('keydown', onKeyDown);
      window.removeEventListener('popstate', onPop);
      window.removeEventListener('forge-takeover', onLowered);
      window.removeEventListener('forge-file-prompt-cancel', onCancel);
      overlay.remove();
      // **The entry this prompt pushed goes with it**, unless a newer prompt
      // took it over or the pop that ended it already left it behind.
      if (!options.keepEntry && !options.popped && heldState()[PROMPT_ENTRY] === true) {
        history.back();
      }
      if (previous !== null && previous.isConnected) previous.focus();
      resolve(files);
    }
  });
}

/** The base64 body as bytes. */
function base64Bytes(data: string): Uint8Array {
  const binary = atob(data);
  const bytes = new Uint8Array(binary.length);
  for (let at = 0; at < binary.length; at += 1) bytes[at] = binary.charCodeAt(at);
  return bytes;
}

/**
 * The line the takeover draws for a download that did not reach a save door.
 *
 * **A dropped offer is not a failed save.** An offer the backlog dropped
 * never reached a save door at all, so it says so; anything that did reach
 * one keeps the words it always had. The title agrees with the body's count:
 * a known many is the only case that reads plural.
 */
export function downloadRefusal(download: BrowserDownloadWire): string {
  if (!download.dropped) return 'the download was not saved';
  return download.lost !== null && download.lost !== 1
    ? 'downloads were dropped before they were read'
    : 'a download was dropped before it was read';
}

/**
 * Save one finished download through a Blob anchor, answering the refusal
 * words when the offer carries an error or was dropped, and `null` on a save
 * or a frame that offers nothing at all.
 */
export function saveDownloadOnWeb(download: BrowserDownloadWire): string | null {
  if (download.error !== null || download.dropped) return downloadRefusal(download);
  if (download.data === null) return null;
  try {
    const bytes = base64Bytes(download.data);
    const blob = new Blob([bytes as BlobPart]);
    const url =
      typeof URL.createObjectURL === 'function'
        ? URL.createObjectURL(blob)
        : `data:application/octet-stream;base64,${download.data}`;
    const anchor = document.createElement('a');
    anchor.href = url;
    anchor.download = download.name;
    anchor.style.display = 'none';
    document.body.appendChild(anchor);
    try {
      anchor.click();
    } finally {
      anchor.remove();
      if (url.startsWith('blob:') && typeof URL.revokeObjectURL === 'function') {
        // **The revoke waits for a later task.** Firefox and Safari resolve
        // the download after the click returns, and revoking synchronously
        // can cancel it.
        setTimeout(() => URL.revokeObjectURL(url), 0);
      }
    }
  } catch {
    return 'the download was not saved';
  }
  return null;
}
