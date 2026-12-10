// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it } from 'vitest';

import type { Turn as HeldTurn } from './conversation';
import Turn from './Turn.svelte';

/**
 * What a turn attached, as MOUNTED DOM.
 *
 * A pasted image used to draw as a mime+size text line while the same image in
 * a tool result opened onto the picture (the row `Call.svelte` draws). The
 * attachment row now takes that same click-to-expand shape for an image the
 * wire carried a payload for: the line names the file, and opening it draws
 * the picture from the payload's own data URL. A document keeps the text line
 * and opens onto nothing - there is no picture - and an image the wire sent
 * without a payload (a URL, or a read turn's measured row) draws the line
 * alone.
 */
const PNG =
  'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=';

/** A user turn carrying `content`, as the page holds it. */
const mine = (content: unknown[]): HeldTurn => ({
  key: 't1',
  messages: [{ type: 'user', uuid: 'u1', message: { role: 'user', content } }],
  live: false,
});

const draw = (turn: HeldTurn): ReturnType<typeof mount> =>
  mount(Turn, { target: document.body, props: { turn } });

/** The expandable attachment row, or a failure naming what was drawn instead. */
const attshot = (): HTMLDetailsElement => {
  const row = document.querySelector('details.attshot');
  if (!(row instanceof HTMLDetailsElement)) {
    throw new Error('the attachment drew no expandable row');
  }
  return row;
};

describe("a turn's attachment, mounted", () => {
  afterEach(() => {
    document.body.innerHTML = '';
  });

  it('opens onto the picture an image was pasted as', () => {
    const app = draw(
      mine([
        { type: 'text', text: 'what is wrong with this layout?' },
        {
          type: 'image',
          source: { type: 'base64', media_type: 'image/png', data: PNG },
        },
      ]),
    );
    try {
      flushSync();
      const row = attshot();
      const summary = row.querySelector('summary');
      expect(summary?.textContent, 'the line names the file').toContain('image/png');
      expect(summary?.textContent, 'and states the size the payload weighs').toContain('68 B');
      expect(summary?.querySelector('.arw'), 'and says the row opens').not.toBeNull();
      expect(row.querySelector('img'), 'a closed row decodes nothing').toBeNull();

      row.open = true;
      row.dispatchEvent(new Event('toggle'));
      flushSync();
      const img = row.querySelector('img');
      expect(img?.getAttribute('src'), 'the picture draws from its own payload').toBe(
        `data:image/png;base64,${PNG}`,
      );
      expect(img?.getAttribute('alt'), 'named for a reader who cannot see it').toBe('image/png');
    } finally {
      void unmount(app);
    }
  });

  it('draws a document as the text line it is, opening onto nothing', () => {
    const app = draw(
      mine([
        { type: 'text', text: 'read this' },
        {
          type: 'document',
          source: { type: 'base64', media_type: 'application/pdf', data: 'JVBERi0xLjQK' },
        },
      ]),
    );
    try {
      flushSync();
      expect(document.querySelector('details.attshot'), 'nothing to open').toBeNull();
      const line = document.querySelector('.attrow');
      expect(line?.textContent, 'the document is named').toContain('application/pdf');
      expect(line?.querySelector('img'), 'and no pixels are drawn for it').toBeNull();
    } finally {
      void unmount(app);
    }
  });

  it('draws an image with no payload as the text line, as before', () => {
    const app = draw(
      mine([
        { type: 'text', text: 'this one is a link' },
        {
          type: 'image',
          source: { type: 'url', media_type: 'image/png', url: 'https://example.test/a.png' },
        },
      ]),
    );
    try {
      flushSync();
      expect(document.querySelector('details.attshot'), 'nothing to open').toBeNull();
      const line = document.querySelector('.attrow');
      expect(line?.textContent, 'the image is still named').toContain('image/png');
      expect(line?.querySelector('img'), 'and no pixels are drawn for it').toBeNull();
    } finally {
      void unmount(app);
    }
  });
});
