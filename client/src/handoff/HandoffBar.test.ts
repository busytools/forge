// @vitest-environment jsdom
import { createRawSnippet, flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import HandoffBar from './HandoffBar.svelte';

let app: ReturnType<typeof mount> | null = null;

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  document.body.innerHTML = '';
});

/** The controls slot the bar hands to a surface. */
function controls(): ReturnType<typeof createRawSnippet> {
  return createRawSnippet(() => ({ render: () => '<span class="ctl">a control</span>' }));
}

/** One bar, mounted with the shared defaults and whatever the test overrides. */
function drawn(over: Record<string, unknown> = {}): HTMLElement {
  app = mount(HandoffBar, {
    target: document.body,
    props: {
      kind: 'browser',
      title: 'browser hand-off · tab 2',
      onback: () => {},
      controls: controls(),
      ...over,
    },
  });
  flushSync();
  return document.body;
}

describe('the shared hand-off bar', () => {
  it('draws the return, the kind, the title, the subtitle, the state and the controls slot', () => {
    const onback = vi.fn();
    const body = drawn({
      kind: 'terminal',
      title: 'terminal hand-off · terminal 1',
      subtitle: '· zsh · ~/Projects/forge',
      state: { text: 'you have control', tone: 'accent' },
      stateClass: 'tn-state',
      onback,
    });

    const back = body.querySelector<HTMLButtonElement>('.hf-btn.d');
    expect(back?.textContent?.trim(), 'the return names chat').toBe('back to chat');
    back?.click();
    expect(onback, 'the return goes back').toHaveBeenCalledTimes(1);

    expect(body.querySelector('.hf-kind svg'), 'the kind mark is drawn').not.toBeNull();
    expect(body.querySelector('.hf-title')?.textContent, 'the title is the mono subject').toBe(
      'terminal hand-off · terminal 1',
    );
    expect(body.querySelector('.hf-sub')?.textContent, 'the subtitle rides beside it').toBe(
      '· zsh · ~/Projects/forge',
    );
    const state = body.querySelector('.hf-state');
    expect(state?.textContent, 'the state word is drawn').toBe('you have control');
    expect(state?.classList.contains('accent'), 'its tone is a class').toBe(true);
    expect(state?.classList.contains('tn-state'), 'the kind keeps its fixed slot').toBe(true);
    expect(state?.getAttribute('role'), 'the state is announced').toBe('status');
    expect(
      body.querySelector('.hf-acts .ctl'),
      'the surface controls draw in their slot',
    ).not.toBeNull();
  });

  it('leaves the subtitle and the state out when there is nothing to say', () => {
    const body = drawn({ subtitle: '', state: null });
    expect(body.querySelector('.hf-sub'), 'an empty subtitle draws no span').toBeNull();
    expect(body.querySelector('.hf-state'), 'no state draws no state word').toBeNull();
  });

  it('shows the subtitle title on hover when the surface has one', () => {
    const body = drawn({
      subtitle: 'tab 3 · org tabs fixture',
      subtitleTitle: 'http://127.0.0.1:8799/',
    });
    expect(body.querySelector('.hf-sub')?.getAttribute('title')).toBe('http://127.0.0.1:8799/');
    if (app !== null) void unmount(app);
    app = null;
    document.body.innerHTML = '';

    const untitled = drawn({ subtitle: 'tab 3 · org tabs fixture', subtitleTitle: null });
    expect(untitled.querySelector('.hf-sub')?.getAttribute('title')).toBeNull();
  });

  it('lets a surface name its return something else', () => {
    const body = drawn({ backLabel: 'close' });
    expect(body.querySelector('.hf-btn.d')?.textContent?.trim()).toBe('close');
  });

  it('names the region for the keyboard only when the surface asks for it', () => {
    const bare = drawn();
    expect(bare.querySelector('.hf-bar')?.getAttribute('role')).toBeNull();
    expect(bare.querySelector('.hf-bar')?.hasAttribute('tabindex'), 'not a stop by default').toBe(
      false,
    );
    if (app !== null) void unmount(app);
    app = null;
    document.body.innerHTML = '';

    const region = drawn({
      ariaLabel: 'the browser takeover',
      ariaKeyshortcuts: 'Meta+Alt+ArrowDown Meta+Alt+ArrowUp',
    });
    const bar = region.querySelector('.hf-bar');
    expect(bar?.getAttribute('role'), 'a named bar is a region').toBe('region');
    expect(bar?.getAttribute('aria-label')).toBe('the browser takeover');
    expect(bar?.getAttribute('aria-keyshortcuts')).toBe('Meta+Alt+ArrowDown Meta+Alt+ArrowUp');
    expect(bar?.getAttribute('tabindex'), 'the region is a programmatic stop').toBe('-1');
  });

  it('hands its element to the surface and takes it back on teardown', () => {
    const element = vi.fn();
    drawn({ element });
    const bar = document.querySelector('.hf-bar');
    expect(element, 'the surface gets the element it measured').toHaveBeenCalledWith(bar);
    if (app !== null) void unmount(app);
    app = null;
    expect(element, 'teardown reports the element gone').toHaveBeenLastCalledWith(null);
  });
});
