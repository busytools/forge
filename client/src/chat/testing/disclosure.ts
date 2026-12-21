import { flushSync, mount, unmount } from 'svelte';
import type { Component } from 'svelte';

/** Run `draw` over a mounted component, then unmount it and empty the body. */
export function whileMounted<Props extends Record<string, unknown>>(
  component: Component<Props>,
  props: Props,
  draw: () => void,
): void {
  const app = mount(component, { target: document.body, props });
  try {
    flushSync();
    draw();
  } finally {
    void unmount(app);
    document.body.innerHTML = '';
  }
}

/** The options naming the details row a reader toggles. */
interface Row {
  /** The details row's selector; the row itself when absent. */
  selector?: string;
  /** The failure when the row drew no details. */
  missing?: string;
}

/**
 * Mount a disclosure row closed, assert what a closed row says, open it the
 * way a reader does, and assert what the open row says.
 *
 * **Only a mount can show the reader's own open**: SSR pins neither
 * `bind:open` nor the prop's default, so the row is mounted closed (the
 * production default) and then opened through its own details toggle.
 */
export function opensOnToggle<Props extends Record<string, unknown>>(
  component: Component<Props>,
  props: Props,
  closed: (row: HTMLDetailsElement) => void,
  open: (row: HTMLDetailsElement) => void,
  row: Row = {},
): void {
  whileMounted(component, props, () => {
    const details = document.querySelector(row.selector ?? 'details');
    if (!(details instanceof HTMLDetailsElement)) {
      throw new Error(row.missing ?? 'the row drew no details');
    }
    closed(details);
    details.open = true;
    details.dispatchEvent(new Event('toggle'));
    flushSync();
    open(details);
  });
}
