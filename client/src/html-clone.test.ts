// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, beforeEach, describe, expect, it } from 'vitest';

import DiffCode from './chat/DiffCode.svelte';
import Prose from './chat/Prose.svelte';

/**
 * A component's template is cloned out of a `<template>` element, so the
 * clone belongs to the template contents document until it is inserted. A
 * controlled `{@html}` writes into the clone before that, and WebKit parses
 * the fragment in the clone's own document: there it prepended a previously
 * parsed fragment (the stray diff of row 266c920e). Svelte imports every
 * template clone into the page document as of 5.60.2, and this pins it.
 */
const saved = Object.getOwnPropertyDescriptor(Element.prototype, 'innerHTML');

function originalGet(this: Element): string {
  if (saved?.get === undefined) throw new Error('innerHTML has no getter');
  return saved.get.call(this) as string;
}

function originalSet(this: Element, value: string): void {
  if (saved?.set === undefined) throw new Error('innerHTML has no setter');
  saved.set.call(this, value);
}

describe('the element a controlled {@html} writes into', () => {
  let writes: Array<{ tag: string; main: boolean }>;

  beforeEach(() => {
    writes = [];
    Object.defineProperty(Element.prototype, 'innerHTML', {
      configurable: true,
      enumerable: saved?.enumerable === true,
      get: originalGet,
      set(this: Element, value: string) {
        writes.push({ tag: this.tagName, main: this.ownerDocument === document });
        originalSet.call(this, value);
      },
    });
  });

  afterEach(() => {
    if (saved !== undefined) Object.defineProperty(Element.prototype, 'innerHTML', saved);
  });

  it('belongs to the page document for Prose markdown', async () => {
    const app = mount(Prose, { target: document.body, props: { text: '- one\n- two' } });
    flushSync();
    await unmount(app);

    expect(writes.some((write) => write.tag === 'DIV')).toBe(true);
    expect(writes.filter((write) => !write.main)).toEqual([]);
  });

  it('belongs to the page document for a DiffCode patch', async () => {
    const app = mount(DiffCode, {
      target: document.body,
      props: {
        path: '/tmp/probe.py',
        pieces: [
          {
            kind: 'hunk',
            header: '@@ -0,0 +1,2 @@',
            lines: [
              { kind: 'add', text: 'x = 1', old: null, new: 1 },
              { kind: 'add', text: 'y = 2', old: null, new: 2 },
            ],
          },
        ],
      },
    });
    flushSync();
    await Promise.resolve();
    flushSync();
    await unmount(app);

    expect(writes.some((write) => write.tag === 'DIV')).toBe(true);
    expect(writes.filter((write) => !write.main)).toEqual([]);
  });
});
