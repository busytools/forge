/**
 * The browser's two file doors for the server's browser: the page prompt the
 * `browser_file_dialog` frame asks for, and the Blob save a `browser_download`
 * offer reaches.
 *
 * The Tauri platform keeps the native dialog and save window; this is what a
 * page with no shell answers with.
 */

import { flushSync, mount, unmount } from 'svelte';

import FilePrompt from '../components/FilePrompt.svelte';
import type { BrowserDownloadWire, BrowserFileWire } from '../protocol';

/** The caps shared with `forge_primitives::browser`: one pick's total bytes. */
export const MAX_UPLOAD_BYTES = 8 * 1024 * 1024;
/** The cap shared with `forge_primitives::browser`: one pick's file count. */
export const MAX_UPLOAD_FILES = 16;

/**
 * One prompt's answer: the picked files, marked when a newer dialog
 * superseded the prompt. A superseded answer is not the server's dialog and
 * must not be sent back for its stale id; a cancel is a real empty answer.
 */
export type PromptAnswer = BrowserFileWire[] & { superseded?: true };

/** Whether a prompt answer was superseded by a newer dialog. */
export function isSupersededAnswer(answer: BrowserFileWire[]): boolean {
  return (answer as PromptAnswer).superseded === true;
}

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

/** The history-state key carrying this open's token, so a stale flag is foreign. */
const PROMPT_TOKEN = 'forgeFilePromptToken';

/**
 * The token of the open prompt's own history entry, or `null` when none is
 * open. A flag left in history across a reload is not ours: only an entry
 * whose token matches this module's held token belongs to the open prompt.
 */
let heldEntryToken: number | null = null;
let promptTokens = 0;

/** A copy of `state` without the open prompt's history keys. */
export function withoutPromptState(state: Record<string, unknown>): Record<string, unknown> {
  const copy = { ...state };
  delete copy[PROMPT_ENTRY];
  delete copy[PROMPT_TOKEN];
  return copy;
}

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
}): Promise<PromptAnswer> {
  if (typeof document === 'undefined') return Promise.resolve([]);
  supersedeActive?.();
  return new Promise((resolve) => {
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    let finished = false;
    let component: ReturnType<typeof mount> | null = null;
    const supersede = (): void => finish([], { keepEntry: true, superseded: true });
    // A superseded prompt hands its entry to its successor, so push one only
    // when the current entry is not already ours.
    const held = heldState();
    const ownEntry = heldEntryToken !== null && held[PROMPT_TOKEN] === heldEntryToken;
    if (!ownEntry) {
      const token = (promptTokens += 1);
      heldEntryToken = token;
      history.pushState(
        { ...held, [PROMPT_ENTRY]: true, [PROMPT_TOKEN]: token },
        '',
        location.href,
      );
    }

    const onPop = (): void => finish([], { popped: true });
    const onLowered = (event: Event): void => {
      if ((event as CustomEvent<string>).detail !== 'lowered') return;
      finish([]);
    };
    const onCancel = (): void => finish([]);
    window.addEventListener('popstate', onPop);
    window.addEventListener('forge-takeover', onLowered);
    window.addEventListener('forge-file-prompt-cancel', onCancel);

    const host = document.createElement('div');
    document.body.append(host);
    supersedeActive = supersede;
    component = mount(FilePrompt, {
      target: host,
      props: {
        id: options.id,
        multiple: options.multiple,
        onpick: (files: File[]) => pick(files),
        oncancel: () => finish([]),
      },
    });
    flushSync();

    function pick(files: File[]): void {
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
    }

    function finish(
      files: BrowserFileWire[],
      options: { keepEntry?: boolean; popped?: boolean; superseded?: boolean } = {},
    ): void {
      if (finished) return;
      finished = true;
      if (supersedeActive === supersede) supersedeActive = null;
      window.removeEventListener('popstate', onPop);
      window.removeEventListener('forge-takeover', onLowered);
      window.removeEventListener('forge-file-prompt-cancel', onCancel);
      if (component !== null) void unmount(component);
      host.remove();
      // **The entry this prompt pushed goes with it**, unless a newer prompt
      // took it over or the pop that ended it already left it behind.
      const ownEntry = heldEntryToken !== null && heldState()[PROMPT_TOKEN] === heldEntryToken;
      if (!options.keepEntry) heldEntryToken = null;
      if (!options.keepEntry && !options.popped && ownEntry) {
        history.back();
      }
      if (previous !== null && previous.isConnected) previous.focus();
      // **The modal is gone from the document**: a bar left behind a failed
      // surface can take the keyboard back now the prompt has closed.
      window.dispatchEvent(new Event('forge-file-prompt-closed'));
      resolve(
        options.superseded === true ? Object.assign(files, { superseded: true as const }) : files,
      );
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
  if (!download.dropped) {
    if (typeof download.error === 'string' && download.error !== '') {
      return `the download was not saved: ${download.error}`;
    }
    return 'the download was not saved';
  }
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
