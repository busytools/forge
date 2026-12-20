// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { writable } from 'svelte/store';
import { afterEach, describe, expect, it } from 'vitest';

import type { AttentionRow } from '../wire/home';
import AttentionMark from './AttentionMark.svelte';

/** A fixed instant so the wait's age reads as now without a moving clock. */
const NOW_MS = Date.parse('2026-10-10T00:00:00Z');
const now = writable(NOW_MS);

const WAITS: AttentionRow[] = [
  {
    task: 't-1',
    owner: 'orchestrator',
    subject: 'Approve the release',
    words: 'Ship it?',
    at: { secs_since_epoch: Math.floor(NOW_MS / 1000), nanos_since_epoch: 0 },
  },
];

let app: Record<string, unknown> | null = null;

afterEach(async () => {
  if (app !== null) await unmount(app);
  app = null;
  document.body.innerHTML = '';
});

function draw(): void {
  app = mount(AttentionMark, {
    target: document.body,
    props: { waits: WAITS, org: 'TestOrg', project: 'proj', now },
  });
  flushSync();
}

const toggle = (): HTMLButtonElement | null => document.querySelector<HTMLButtonElement>('.attn');
const panel = (): HTMLElement | null => document.querySelector<HTMLElement>('.attn-pop');

describe('the attention mark', () => {
  it('closes the panel on Escape and returns focus to the mark', () => {
    draw();
    const button = toggle();
    if (button === null) throw new Error('the mark drew no button');
    button.click();
    flushSync();
    expect(panel(), 'precondition: the click opened the panel').not.toBeNull();

    const link = document.querySelector<HTMLAnchorElement>('.attn-wait');
    if (link === null) throw new Error('the panel drew no wait');
    link.focus();
    expect(document.activeElement, 'precondition: focus is on the wait').toBe(link);

    link.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();
    expect(panel(), 'Escape closed the panel').toBeNull();
    expect(document.activeElement, 'Escape returned focus to the mark').toBe(button);
  });

  it('keeps the panel open and focus in the modal when a modal owns Escape', () => {
    draw();
    const button = toggle();
    if (button === null) throw new Error('the mark drew no button');
    button.click();
    flushSync();
    expect(panel(), 'precondition: the click opened the panel').not.toBeNull();

    const modal = document.createElement('div');
    modal.setAttribute('role', 'dialog');
    modal.setAttribute('aria-modal', 'true');
    modal.tabIndex = -1;
    document.body.appendChild(modal);
    modal.focus();
    expect(document.activeElement, 'precondition: focus is on the modal').toBe(modal);

    modal.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Escape', bubbles: true, cancelable: true }),
    );
    flushSync();
    expect(panel(), 'Escape closed the panel behind a modal that owns Escape').not.toBeNull();
    expect(document.activeElement, 'focus moved behind the modal').toBe(modal);
  });
});
