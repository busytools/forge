import { describe, expect, it } from 'vitest';

import { Box } from './box.svelte';
import { MAX_IMAGES } from './paste';

/**
 * The draft's images, at the box level: what counts against the prompt's
 * bounds and when a refusal is re-derived. The chip's drawing is the mount
 * tests' and the send wiring is the composer's; these are the rules the box
 * owns.
 */
const file = (type: string, bytes: Uint8Array, name = 'shot.png') => ({
  name,
  type,
  size: bytes.length,
  arrayBuffer: () => Promise.resolve(bytes.slice().buffer),
});

describe("the box's images", () => {
  it('counts only the images that could ride against the prompt bound', async () => {
    const box = new Box();
    for (let at = 0; at < MAX_IMAGES; at += 1) {
      await box.attach(file('image/bmp', new Uint8Array([1]), `bad-${String(at)}.bmp`));
    }
    expect(box.pasteLine, 'refused pastes do not fill a prompt').toBeNull();

    await box.attach(file('image/png', new Uint8Array([1, 2, 3]), 'good.png'));
    expect(
      box.attachments.filter((image) => image.state === 'ready'),
      'the valid image takes a slot the refused ones never held',
    ).toHaveLength(1);
    expect(box.pasteLine, 'and no count refusal is named over it').toBeNull();
  });
});
