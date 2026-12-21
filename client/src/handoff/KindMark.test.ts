import { render } from 'svelte/server';
import { describe, expect, it } from 'vitest';

import KindMark from './KindMark.svelte';
import type { HandoffKind } from './ask';

function draw(kind: HandoffKind): string {
  return render(KindMark, { props: { kind } }).body;
}

describe('the kind mark', () => {
  it('draws a decorative 16px mark for each kind, each its own glyph', () => {
    const browser = draw('browser');
    const terminal = draw('terminal');
    const document = draw('document');
    for (const body of [browser, terminal, document]) {
      expect(body, 'the mark is hidden from a reader who hears the title').toContain(
        'aria-hidden="true"',
      );
      expect(body, 'the mark is drawn in the shared 16px box').toContain('viewBox="0 0 16 16"');
      expect(body, 'the mark is an svg').toContain('<svg');
    }
    expect(browser, 'a browser is a window with a top bar').toContain('y1="6.5"');
    expect(terminal, 'a terminal carries the prompt glyph').toContain('M4.5 6.5');
    expect(document, 'a document is a page with lines').toContain('M4 2.5h5');
    expect(new Set([browser, terminal, document]).size, 'one glyph per kind').toBe(3);
  });
});
