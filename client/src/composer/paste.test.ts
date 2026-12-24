import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

import { repoPath } from '../repo';
import { MAX_IMAGE_BYTES, PASTE_MIME_TYPES, base64Of, readPasted, type PasteFile } from './paste';

/** A file the clipboard hands over, with the bytes it says it carries. */
const pasted = (
  type: string,
  bytes: Uint8Array,
  name = 'shot.png',
  size = bytes.length,
): PasteFile & { reads: number } => {
  const file = {
    name,
    type,
    size,
    reads: 0,
    arrayBuffer: () => {
      file.reads += 1;
      return Promise.resolve(bytes.slice().buffer);
    },
  };
  return file;
};

describe('a pasted image, read off the clipboard', () => {
  it('turns the bytes into the base64 the wire carries', async () => {
    const file = pasted('image/png', new Uint8Array([104, 105]));
    const read = await readPasted(file);
    // jsdom has no createImageBitmap, so the thumbnail falls back to none and
    // the chip draws the payload; the downscale itself is the look's.
    expect(read, 'the image reads').toEqual({ ok: true, data: 'aGk=', bytes: 2, thumb: null });
  });

  it('encodes past a chunk boundary without dropping the tail', () => {
    // The spread that btoa needs cannot take a whole screenshot at once, so the
    // encoder walks it in chunks - and a tail lost at a chunk edge would send a
    // truncated image the server decodes as corrupt.
    const bytes = new Uint8Array(0x8000 * 2 + 1);
    for (let at = 0; at < bytes.length; at += 1) bytes[at] = at % 251;
    const encoded = base64Of(bytes);
    expect(encoded.length, 'every three bytes are four characters').toBe(
      Math.ceil(bytes.length / 3) * 4,
    );
    const back = Uint8Array.from(atob(encoded), (char) => char.charCodeAt(0));
    expect(back.length).toBe(bytes.length);
    expect(back[bytes.length - 1]).toBe(bytes[bytes.length - 1]);
  });

  it('names an unsupported type rather than taking it', async () => {
    const file = pasted('image/bmp', new Uint8Array([1, 2, 3]));
    const read = await readPasted(file);
    expect(read).toEqual({
      ok: false,
      reason: 'Unsupported image type "image/bmp"; png, jpeg, gif or webp only.',
    });
    expect(file.reads, 'and nothing is read for it').toBe(0);
  });

  it('names the weight of an image past the cap, without reading it', async () => {
    const file = pasted('image/png', new Uint8Array([1]), 'huge.png', MAX_IMAGE_BYTES + 1);
    const read = await readPasted(file);
    expect(read).toEqual({ ok: false, reason: 'Weighs 5.1 MB; the most is 5 MB.' });
    expect(file.reads, 'the size is refused before the bytes are read').toBe(0);
  });

  it('takes an image at exactly the cap', async () => {
    const bytes = new Uint8Array(MAX_IMAGE_BYTES);
    const read = await readPasted(pasted('image/webp', bytes, 'edge.webp'));
    expect(read.ok, 'the cap itself is allowed').toBe(true);
  });

  it('refuses an empty image the server would skip in silence', async () => {
    const read = await readPasted(pasted('image/png', new Uint8Array(0)));
    expect(read).toEqual({ ok: false, reason: 'The image is empty.' });
  });

  it('mirrors the mime list the server validates, so the two cannot drift', () => {
    // The server skips an image its validation refuses with only a log line,
    // so a name added there and not here would be a paste that silently
    // never rides. The two lists are one contract.
    const rust = readFileSync(repoPath('crates/forge-primitives/src/attachments.rs'), 'utf8');
    const block = /SUPPORTED_IMAGE_MIME_TYPES\s*:\s*&\[&str\]\s*=\s*&\[([^\]]*)\]/.exec(rust);
    expect(block, 'the server list is findable').not.toBeNull();
    const server = [...(block?.[1] ?? '').matchAll(/"([^"]+)"/g)].map((match) => match[1]);
    expect([...PASTE_MIME_TYPES], 'the client mirrors the server exactly').toEqual(server);
  });

  it('says so when the bytes cannot be read', async () => {
    const file: PasteFile = {
      name: 'broken.png',
      type: 'image/png',
      size: 3,
      arrayBuffer: () => Promise.reject(new Error('the clipboard went away')),
    };
    const read = await readPasted(file);
    expect(read).toEqual({ ok: false, reason: 'Could not be read.' });
  });
});
