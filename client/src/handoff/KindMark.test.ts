import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';

import KindMark from './KindMark.svelte';
import type { HandoffKind } from './ask';

function draw(kind: HandoffKind): string {
  return render(KindMark, { props: { kind } }).body;
}

describe('the kind mark', () => {
  it('draws a decorative mark for each kind, each its own glyph', () => {
    const browser = draw('browser');
    const terminal = draw('terminal');
    const document = draw('document');
    for (const body of [browser, terminal, document]) {
      expect(body, 'the mark is hidden from a reader who hears the title').toContain(
        'aria-hidden="true"',
      );
    }
    expect(new Set([browser, terminal, document]).size, 'one glyph per kind').toBe(3);
  });
});
