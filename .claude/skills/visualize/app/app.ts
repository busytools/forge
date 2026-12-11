import type { ClipManifest } from "../kit/model/records.ts";
import type { Explanation } from "../kit/model/types.ts";
import { createDirector, type DirectorHandle } from "../kit/director/dom.ts";

/**
 * The page entry. The build generates a small entry that imports the
 * example's explanation and its voice.json, then calls `mount`; nothing here
 * names a specific example. The director installs `window.__studio`, which is
 * the control surface the headless check drives.
 */

let current: DirectorHandle | null = null;

export function mount(
  explanation: Explanation,
  clips: ClipManifest | null,
  root: HTMLElement,
): void {
  current?.destroy();
  current = createDirector(explanation, clips, root);
  window.__studio = current.api;
}
