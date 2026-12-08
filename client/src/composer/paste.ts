/**
 * The images a draft can carry.
 *
 * A pasted image is read here, bounded before it ever reaches the wire, and
 * settled into the state the composer's chip draws. **The bounds are the
 * server's own**: `forge_primitives::image` accepts exactly four mime types
 * and `validate_image` refuses everything else, so a paste the server would
 * skip has to be refused here by name - the bridge drops an invalid image
 * with a log line, which is a silent loss for the reader.
 *
 * The size and count bounds are where the wire's own limit lives: one
 * outbound command is capped at 16 MiB by the server's transport, so the
 * images riding one prompt are held well under it, with room for the prompt's
 * words and the command's envelope. A base64 image is four characters per
 * three bytes, which is what the total bound counts.
 */

/** The mime types an attachment may carry, mirroring the server's own list. */
export const PASTE_MIME_TYPES = ['image/png', 'image/jpeg', 'image/gif', 'image/webp'] as const;

/** The most one image may weigh, decoded: the API's own per-image limit. */
export const MAX_IMAGE_BYTES = 5 * 1024 * 1024;

/** The most images one prompt carries. */
export const MAX_IMAGES = 4;

/** The most base64 one prompt's images may add up to, under the 16 MiB message cap. */
export const MAX_TOTAL_BASE64 = 15 * 1024 * 1024;

/** One image a draft carries, in the state its chip draws. */
export interface PastedImage {
  /** The chip's identity in the list, and its DOM key. */
  id: string;
  /** The name the clipboard gave it, or the fallback for one that carried none. */
  name: string;
  mime: string;
  state: 'reading' | 'ready' | 'error';
  /** The base64 payload, once read; `null` until then and on a refusal. */
  data: string | null;
  /**
   * A small data URL for the chip's thumbnail, or `null` where the platform
   * cannot make one - the chip then draws the payload itself.
   */
  thumb: string | null;
  bytes: number | null;
  /** Why the paste was refused, on the chip that names the image. */
  reason: string | null;
}

/** The part of a clipboard `File` the reader needs, which a test can stand in for. */
export interface PasteFile {
  name: string;
  type: string;
  size: number;
  arrayBuffer(): Promise<ArrayBuffer>;
}

/** What reading one pasted file came to. */
export type PasteRead =
  { ok: true; data: string; bytes: number; thumb: string | null } | { ok: false; reason: string };

/** The longest side a chip's thumbnail needs, at a phone's pixel density. */
const THUMB_PX = 68;

/**
 * A small picture for the chip, so a 34px square is not rasterized from a
 * multi-megabyte screenshot.
 *
 * The payload itself still rides the send; this is a second, tiny copy kept
 * only for the chip. Where the platform has no `createImageBitmap` or canvas
 * (older webviews, and jsdom), `null` is answered and the chip draws the
 * payload itself, which is the behaviour every client had before.
 */
async function thumbnailOf(buffer: ArrayBuffer, mime: string): Promise<string | null> {
  if (typeof createImageBitmap !== 'function' || typeof document === 'undefined') return null;
  try {
    const bitmap = await createImageBitmap(new Blob([buffer], { type: mime }));
    const largest = Math.max(bitmap.width, bitmap.height);
    if (largest <= THUMB_PX) {
      bitmap.close();
      return null;
    }
    const scale = THUMB_PX / largest;
    const canvas = document.createElement('canvas');
    canvas.width = Math.max(1, Math.round(bitmap.width * scale));
    canvas.height = Math.max(1, Math.round(bitmap.height * scale));
    const context = canvas.getContext('2d');
    if (context === null) {
      bitmap.close();
      return null;
    }
    context.drawImage(bitmap, 0, 0, canvas.width, canvas.height);
    bitmap.close();
    return canvas.toDataURL('image/png');
  } catch {
    return null;
  }
}

/** The chain a pasted image's identity is minted from, unique within the page. */
let pastes = 0;

/** The identity one pasted image carries, which is its chip's DOM key. */
export function nextPasteId(): string {
  pastes += 1;
  return `paste-${String(pastes)}`;
}

/** The base64 a byte array is carried as, in chunks `btoa` can take. */
export function base64Of(bytes: Uint8Array): string {
  // The spread a `btoa` call needs cannot take a screenshot's whole buffer at
  // once; a lost tail at a chunk edge would send an image that decodes corrupt.
  const chunk = 0x8000;
  let binary = '';
  for (let at = 0; at < bytes.length; at += chunk) {
    binary += String.fromCharCode(...bytes.subarray(at, at + chunk));
  }
  return btoa(binary);
}

/** Whether the mime type is one the server's image validation takes. */
function supported(mime: string): boolean {
  return (PASTE_MIME_TYPES as readonly string[]).includes(mime);
}

/** The bytes a base64 payload a prompt carries will add up to. */
export function base64Weight(images: readonly PastedImage[]): number {
  return images.reduce((total, image) => total + (image.data?.length ?? 0), 0);
}

/**
 * One pasted file, read and validated, as the chip will draw it.
 *
 * The rejected cases are all named: the server skips an image it cannot
 * validate, so a paste it would skip is refused here instead - never a chip
 * that draws as attached and then does not ride.
 */
export async function readPasted(file: PasteFile): Promise<PasteRead> {
  if (!supported(file.type)) {
    return {
      ok: false,
      reason: `Unsupported image type "${file.type}"; png, jpeg, gif or webp only.`,
    };
  }
  if (file.size === 0) {
    return { ok: false, reason: 'The image is empty.' };
  }
  if (file.size > MAX_IMAGE_BYTES) {
    return { ok: false, reason: `Weighs ${mb(file.size)}; the most is 5 MB.` };
  }
  let buffer: ArrayBuffer;
  try {
    buffer = await file.arrayBuffer();
  } catch {
    return { ok: false, reason: 'Could not be read.' };
  }
  const bytes = new Uint8Array(buffer);
  return {
    ok: true,
    data: base64Of(bytes),
    bytes: bytes.length,
    thumb: await thumbnailOf(buffer, file.type),
  };
}

/** A byte count in the one decimal a refusal's sentence reads in. */
function mb(count: number): string {
  // Rounded UP, so a file one byte over the cap reads as over it rather than
  // as the cap itself ("Weighs 5.0 MB; the most is 5 MB").
  return `${(Math.ceil((count / (1024 * 1024)) * 10) / 10).toFixed(1)} MB`;
}
