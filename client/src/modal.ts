/** Whether a modal dialog owns the keyboard right now. */
export function modalOpen(): boolean {
  return document.querySelector('[aria-modal="true"]') !== null;
}
