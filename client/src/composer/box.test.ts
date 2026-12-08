import { describe, expect, it } from 'vitest';

import { Box } from './box.svelte';
import { MAX_IMAGE_BYTES, MAX_IMAGES } from './paste';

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

  it('refuses the image that passes the 15 MB total, and promotes it when room frees', async () => {
    const box = new Box();
    // Three full-size images: two fit the total, the third does not.
    const big = (name: string) => file('image/png', new Uint8Array(MAX_IMAGE_BYTES), name);
    await box.attach(big('one.png'));
    await box.attach(big('two.png'));
    await box.attach(big('three.png'));

    const third = box.attachments.find((image) => image.name === 'three.png');
    expect(third?.state, 'the third is refused for the total').toBe('error');
    expect(third?.reason, 'with the bound named').toContain('past the 15 MB');
    expect(box.ridingAttachments(), 'and it does not ride').toHaveLength(2);

    const first = box.attachments[0];
    if (first === undefined) throw new Error('the first chip is there');
    box.removeAttachment(first.id);
    expect(
      box.attachments.find((image) => image.name === 'three.png')?.state,
      'and it is admitted once the draft has room',
    ).toBe('ready');
    expect(box.ridingAttachments()).toHaveLength(2);
  });

  it('names a nameless paste in the count refusal', async () => {
    const box = new Box();
    for (let at = 0; at < MAX_IMAGES; at += 1) {
      await box.attach(file('image/png', new Uint8Array([at + 1])));
    }
    await box.attach(file('image/png', new Uint8Array([9]), ''));
    expect(box.pasteLine?.text, 'the line uses the same fallback the chip does').toContain(
      'pasted image was not added',
    );
  });

  it('bounds the refusals it draws', async () => {
    const box = new Box();
    for (let at = 0; at < MAX_IMAGES + 2; at += 1) {
      await box.attach(file('image/bmp', new Uint8Array([1]), `bad-${String(at)}.bmp`));
    }
    const refused = box.attachments.filter((image) => image.state === 'error');
    expect(refused, 'a prompt-worth of refusals, and no more').toHaveLength(MAX_IMAGES);
    expect(
      refused.some((image) => image.name === 'bad-0.bmp'),
      'the oldest went first',
    ).toBe(false);
  });

  it('bounds the refused payloads it keeps for promotion', async () => {
    const box = new Box();
    const big = (name: string) => file('image/png', new Uint8Array(MAX_IMAGE_BYTES), name);
    for (const name of ['a', 'b', 'c', 'd', 'e']) await box.attach(big(`${name}.png`));

    const refused = box.attachments.filter((image) => image.state === 'error');
    expect(refused, 'each refusal keeps its chip').toHaveLength(3);
    expect(
      refused.filter((image) => image.data !== null),
      'but the payloads kept for promotion stay under the prompt bound',
    ).toHaveLength(2);
    expect(
      box.attachments.find((image) => image.name === 'c.png')?.data,
      'the oldest payload went first',
    ).toBeNull();
    expect(
      box.attachments.find((image) => image.name === 'c.png')?.reason,
      'and its reason turns past tense rather than claiming a total that may not hold',
    ).toContain('Was past the 15 MB');

    // The de-payloaded chip can never be re-admitted; freeing room must not
    // promote it or trip the promotion pass.
    const first = box.attachments[0];
    if (first === undefined) throw new Error('the first chip is there');
    box.removeAttachment(first.id);
    expect(
      box.attachments.find((image) => image.name === 'c.png')?.state,
      'it stays refused once its payload is gone',
    ).toBe('error');
  });

  it('bounds a burst of refusals from one clipboard gesture', async () => {
    const box = new Box();
    for (let at = 0; at < MAX_IMAGES; at += 1) {
      await box.attach(file('image/bmp', new Uint8Array([1]), `pre-${String(at)}.bmp`));
    }
    // One paste's files all attach before any read settles, so the bound has
    // to trim on the settle as well as at the next attach.
    const burst = Array.from({ length: MAX_IMAGES }, (_, at) =>
      box.attach(file('image/bmp', new Uint8Array([1]), `burst-${String(at)}.bmp`)),
    );
    await Promise.all(burst);

    expect(
      box.attachments.filter((image) => image.state === 'error').length,
      'no burst outgrows a prompt-worth of refusals',
    ).toBeLessThanOrEqual(MAX_IMAGES);
  });
});
