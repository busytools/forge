// @vitest-environment jsdom
import { createRawSnippet, flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import HandoffCard from './HandoffCard.svelte';

let app: ReturnType<typeof mount> | null = null;

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  document.body.innerHTML = '';
});

/** One card, mounted inside the dock's own wrapper and whatever the test overrides. */
function drawn(over: Record<string, unknown> = {}): HTMLElement {
  app = mount(HandoffCard, {
    target: document.body,
    props: {
      kind: 'browser',
      title: 'browser hand-off · tab 2',
      reason: 'Sign in to the staging console and tell me what the queue shows.',
      description:
        'Open shows the page the session prepared. Done answers without opening; Not now declines.',
      ...over,
    },
  });
  flushSync();
  return document.body;
}

/** A button in the card's action row whose label is `label`, if drawn. */
function action(body: HTMLElement, label: string): HTMLButtonElement | null {
  return (
    [...body.querySelectorAll<HTMLButtonElement>('.hc-acts button')].find(
      (button) => button.textContent?.trim() === label,
    ) ?? null
  );
}

describe('the shared hand-off card', () => {
  it('draws the kind mark, needs you, the title, the reason and the description', () => {
    const body = drawn();
    expect(body.querySelector('.hc')?.getAttribute('data-kind'), 'the card names its kind').toBe(
      'browser',
    );
    expect(body.querySelector('.hc-kind svg'), 'the kind carries its mark').not.toBeNull();
    expect(body.querySelector('.hc-tag')?.textContent?.trim(), 'the card says it needs you').toBe(
      '⚠ needs you',
    );
    expect(body.querySelector('.hc-title')?.textContent, 'the title is the kind and subject').toBe(
      'browser hand-off · tab 2',
    );
    expect(body.querySelector('.hc-reason')?.textContent, 'the reason is verbatim').toBe(
      'Sign in to the staging console and tell me what the queue shows.',
    );
    expect(
      body.querySelector('.hc-desc')?.textContent,
      'the description says what the verbs do',
    ).toContain('Done answers without opening');
  });

  it('draws Open, the primary answer and Not now, and each calls its own handler', () => {
    const open = vi.fn();
    const primary = vi.fn();
    const notNow = vi.fn();
    const body = drawn({
      open: { label: 'Open browser', onpress: open },
      primary: { label: 'Done', onpress: primary },
      notNow: { onpress: notNow },
    });
    const openButton = action(body, 'Open browser');
    const primaryButton = action(body, 'Done');
    const notNowButton = action(body, 'Not now');
    expect(openButton?.classList.contains('p'), 'Open is the primary action').toBe(true);
    expect(primaryButton, 'the primary answer is drawn').not.toBeNull();
    expect(notNowButton?.classList.contains('d'), 'Not now is the quiet door').toBe(true);
    openButton?.click();
    primaryButton?.click();
    notNowButton?.click();
    expect(open, 'Open opens the surface').toHaveBeenCalledTimes(1);
    expect(primary, 'the primary answers').toHaveBeenCalledTimes(1);
    expect(notNow, 'Not now declines').toHaveBeenCalledTimes(1);
  });

  it('lets the surface name Not now, and draws only the actions it was given', () => {
    const body = drawn({ notNow: { label: 'Later', onpress: () => {} } });
    expect(action(body, 'Later'), 'the surface owns the label').not.toBeNull();
    expect(action(body, 'Open browser'), 'no open handler, no Open').toBeNull();
    expect(action(body, 'Done'), 'no primary handler, no primary').toBeNull();
  });

  it('leaves the reason out when blank and draws the carried note when there is one', () => {
    const body = drawn({
      reason: '   ',
      note: 'the queue is stuck on the retry step',
    });
    expect(body.querySelector('.hc-reason'), 'a blank reason draws no row').toBeNull();
    expect(body.querySelector('.hc-note')?.textContent, 'the carried words are named').toContain(
      "What you said at the bar is in the chat's draft: the queue is stuck on the retry step",
    );
  });

  it('puts the dock fold control at the end of the head', () => {
    const fold = createRawSnippet(() => ({
      render: () => '<button class="fold">fold</button>',
    }));
    const body = drawn({ fold });
    expect(
      body.querySelector('.hc-head .hc-end .fold'),
      'the fold sits at the head end',
    ).not.toBeNull();
  });

  it('draws the live line in place of the description and the actions', () => {
    const body = drawn({
      live: 'the browser is open over the window',
      open: { label: 'Open browser', onpress: () => {} },
      primary: { label: 'Done', onpress: () => {} },
      notNow: { onpress: () => {} },
    });
    expect(body.querySelector('.hc-live')?.textContent).toBe('the browser is open over the window');
    expect(body.querySelector('.hc-desc'), 'the description stands down while live').toBeNull();
    expect(body.querySelector('.hc-acts'), 'and so do the actions').toBeNull();
  });
});
