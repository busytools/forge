// @vitest-environment jsdom
import { flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import AttachmentChip from './AttachmentChip.svelte';
import type { PastedImage } from './paste';

/**
 * What a pasted image draws while it waits to ride a prompt.
 *
 * Three states, each drawn as itself: the bytes still being read, the image
 * ready with its thumbnail, and the paste the box refused with the reason it
 * refused it - named on the chip, never dropped in silence. The remove
 * control is a real button, so it is reachable by keyboard as well as touch.
 */
const ready: PastedImage = {
  id: 'p1',
  name: 'shot.png',
  mime: 'image/png',
  state: 'ready',
  data: 'aGk=',
  thumb: null,
  bytes: 2,
  reason: null,
};

const draw = (image: PastedImage, onremove = (): void => {}): ReturnType<typeof mount> => {
  const app = mount(AttachmentChip, { target: document.body, props: { image, onremove } });
  flushSync();
  return app;
};

afterEach(() => {
  document.body.innerHTML = '';
});

describe('a pasted image, drawn', () => {
  it('draws the picture it holds, named and weighed, with its way off', () => {
    const app = draw(ready);
    try {
      const thumb = document.querySelector('img');
      expect(thumb?.getAttribute('src'), 'the thumbnail comes from the payload itself').toBe(
        'data:image/png;base64,aGk=',
      );
      expect(thumb?.getAttribute('alt'), 'a reader who cannot see it hears what it is').toBe(
        'preview of shot.png',
      );
      const drawn = document.body.textContent ?? '';
      expect(drawn, 'the chip names the image').toContain('shot.png');
      expect(drawn, 'and states its size').toContain('2 B');
      expect(
        document.querySelector('[role="status"]')?.textContent,
        'the state line is the live region a reader hears',
      ).toContain('2 B');
      const remove = document.querySelector('button');
      expect(remove?.getAttribute('aria-label'), 'the control names what it removes').toBe(
        'remove shot.png',
      );
    } finally {
      void unmount(app);
    }
  });

  it('draws the small thumbnail when the platform made one', () => {
    // The chip must not hand the renderer a full screenshot for a 34px square.
    const app = draw({ ...ready, thumb: 'data:image/png;base64,dGh1bWI=' });
    try {
      expect(document.querySelector('img')?.getAttribute('src'), 'the downscaled copy').toBe(
        'data:image/png;base64,dGh1bWI=',
      );
    } finally {
      void unmount(app);
    }
  });

  it('calls the box when the remove control is used', () => {
    const onremove = vi.fn();
    const app = draw(ready, onremove);
    try {
      const button = document.querySelector('button');
      button?.focus();
      button?.dispatchEvent(
        new MouseEvent('click', { bubbles: true, cancelable: true, detail: 0 }),
      );
      expect(onremove, 'the press reaches the box that holds the image').toHaveBeenCalledTimes(1);
      expect(onremove, 'and says the keyboard made it').toHaveBeenCalledWith(true);
    } finally {
      void unmount(app);
    }
  });

  it('tells a pointer press from a keyboard one', () => {
    const onremove = vi.fn();
    const app = draw(ready, onremove);
    try {
      document
        .querySelector('button')
        ?.dispatchEvent(new MouseEvent('click', { bubbles: true, cancelable: true, detail: 1 }));
      expect(onremove, 'a click is not a keyboard activation').toHaveBeenCalledWith(false);
    } finally {
      void unmount(app);
    }
  });

  it('draws the reading state while the bytes are still coming', () => {
    const app = draw({ ...ready, state: 'reading', data: null, bytes: null });
    try {
      expect(document.querySelector('img'), 'there is nothing to show yet').toBeNull();
      expect(document.body.textContent ?? '', 'the chip says what it is doing').toContain(
        'reading',
      );
      expect(
        document.querySelector('[role="status"]')?.textContent,
        'and the live region carries it',
      ).toContain('reading');
    } finally {
      void unmount(app);
    }
  });

  it('draws a refused paste with the reason, in the failure tone', () => {
    const app = draw({
      ...ready,
      state: 'error',
      data: null,
      bytes: null,
      reason: 'Weighs 5.0 MB; the most is 5 MB.',
    });
    try {
      expect(document.querySelector('img'), 'no thumbnail for a refused paste').toBeNull();
      expect(document.body.textContent ?? '', 'the reason is named on the chip').toContain(
        'Weighs 5.0 MB; the most is 5 MB.',
      );
      expect(
        document.querySelector('[role="status"]')?.textContent,
        'and the live region announces the refusal',
      ).toContain('Weighs 5.0 MB');
      expect(
        document.querySelector('.paste')?.className,
        'and it wears the failure tone',
      ).toContain('bad');
    } finally {
      void unmount(app);
    }
  });
});
