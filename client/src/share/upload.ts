/**
 * The share sheet's wire to the server: the files a share handed this app,
 * and the upload that puts them in a seat's inbox.
 *
 * **The page runs the upload over its own socket.** The shell exposes the
 * cached copy's bytes through the platform's block read; this validates the
 * share, asks the server to begin or resume, reads each file in 1 MiB blocks
 * and streams them as 64 KiB kind-6 frames, and ends the upload for the paths
 * the prompt names.
 */

import { platform } from '../platform';
import { ChunkDrainTimeout, type Connection } from '../socket';
import type { SessionSlot } from '../wire/types';

/** The most one share may carry, enforced here and on the server too. */
export const MAX_SHARE_BYTES = 200 * 1024 * 1024;

/** One file chunk's binary kind, matching the server's `Kind::FileChunk`. */
const FILE_CHUNK_TAG = 6;

/** One frame's payload cap: 64 KiB keeps the per-frame overhead small. */
const CHUNK = 64 * 1024;

/** One page read block: 1 MiB of file bytes per IPC round trip, sliced into frames. */
const READ_BLOCK = 1024 * 1024;

/** One file the share handed the app: a cache path and what it holds. */
export interface SharedFile {
  path: string;
  name: string;
  size: number;
  mime: string | null;
}

/**
 * What the shell's share intake answers: the files, why there are none, or
 * that the share carried no file at all.
 *
 * **`empty` is not an error**: a SEND with no stream is a share of nothing
 * and draws the sheet's neutral line, while `error` is a share the intake
 * could not read and draws its reason.
 */
export interface Shared {
  files: SharedFile[];
  error: string | null;
  empty: boolean;
  /**
   * The words the share carried, when it carried any.
   *
   * **Words alone are a share**: they are sent as an ordinary prompt with no
   * upload, and words shared beside files seed the box that goes with them.
   */
  text: string | null;
}

/**
 * One upload's progress.
 *
 * `begin` comes first: the upload's id, which a retry needs to resume it,
 * whether the server still held the previous attempt, and the offsets it
 * already has. `progress` follows once per frame with the bytes of one file
 * that have crossed.
 */
export type ShareProgress =
  | {
      kind: 'begin';
      upload_id: number;
      attempted: boolean;
      resumed: boolean;
      received: number[];
    }
  | { kind: 'progress'; file: number; sent: number; total: number };

/** What one upload answers: the absolute paths the server wrote. */
export interface Uploaded {
  paths: string[];
}

/** The upload, as the sheet calls it; a test hands its own. */
export type UploadFn = (
  connection: Connection,
  seat: SessionSlot,
  files: SharedFile[],
  uploadId: number | null,
  onProgress: (progress: ShareProgress) => void,
) => Promise<Uploaded>;

/** A reply body narrowed by its own rule: an object is the answer, a string is the refusal. */
function answer(body: unknown): Record<string, unknown> {
  if (typeof body === 'string') throw new Error(body);
  if (body === null || body === undefined) throw new Error('the server answered nothing');
  if (typeof body === 'object' && !Array.isArray(body)) {
    return body as Record<string, unknown>;
  }
  throw new Error(`the server answered something unexpected: ${JSON.stringify(body)}`);
}

/** One chunk's base64 body as bytes. */
function bytesOf(data: string): Uint8Array {
  const binary = atob(data);
  const bytes = new Uint8Array(binary.length);
  for (let at = 0; at < binary.length; at += 1) bytes[at] = binary.charCodeAt(at);
  return bytes;
}

/** One error as its sentence. */
function whyText(why: unknown): string {
  return why instanceof Error ? why.message : String(why);
}

/**
 * One file chunk's frame: the tag, the upload, the file index, the offset and
 * the payload, all little-endian.
 */
function buildChunkFrame(
  uploadId: number,
  fileIndex: number,
  offset: number,
  bytes: Uint8Array,
): Uint8Array {
  const frame = new Uint8Array(15 + bytes.length);
  const view = new DataView(frame.buffer);
  frame[0] = FILE_CHUNK_TAG;
  view.setBigUint64(1, BigInt(uploadId), true);
  view.setUint16(9, fileIndex, true);
  view.setUint32(11, offset, true);
  frame.set(bytes, 15);
  return frame;
}

/** Begin an upload, answering the id its chunks name. */
async function begin(
  connection: Connection,
  seat: SessionSlot,
  files: SharedFile[],
): Promise<number> {
  const declared = files.map((file) => ({ name: file.name, size: file.size, mime: file.mime }));
  const body = answer(
    await connection.dispatch({ file_upload_begin: { key: seat, files: declared } }),
  );
  const id = body['upload_id'];
  if (typeof id !== 'number' || !Number.isInteger(id) || id < 0) {
    throw new Error("the server's answer named no upload");
  }
  return id;
}

/** The offsets a held upload already has; a refusal throws and the caller begins anew. */
async function resume(
  connection: Connection,
  seat: SessionSlot,
  uploadId: number,
): Promise<number[]> {
  const body = answer(
    await connection.dispatch({ file_upload_resume: { key: seat, upload_id: uploadId } }),
  );
  const rows = body['received'];
  if (!Array.isArray(rows)) return [];
  return rows.map((row) =>
    typeof row === 'number' && Number.isInteger(row) && row >= 0 ? row : 0,
  );
}

/** The paths an ended upload wrote. */
function pathsOf(value: unknown): string[] {
  if (!Array.isArray(value)) throw new Error("the server's answer named no paths");
  const paths: string[] = [];
  for (const row of value) {
    if (typeof row !== 'string') {
      throw new Error(`the server's paths carried a non-string: ${JSON.stringify(row)}`);
    }
    paths.push(row);
  }
  return paths;
}

/** End an upload, answering the paths it wrote. */
async function end(connection: Connection, seat: SessionSlot, uploadId: number): Promise<string[]> {
  const body = answer(
    await connection.dispatch({ file_upload_end: { key: seat, upload_id: uploadId } }),
  );
  return pathsOf(body['paths']);
}

/** One file's bytes from `start`, read in 1 MiB blocks and sent as awaited 64 KiB frames. */
async function sendFile(
  connection: Connection,
  uploadId: number,
  index: number,
  file: SharedFile,
  start: number,
  onProgress: (progress: ShareProgress) => void,
): Promise<void> {
  if (index > 0xffff) throw new Error('the share carries too many files');
  if (start > file.size) throw new Error(`${file.name} is shorter than the server's offset`);
  let offset = start;
  while (offset < file.size) {
    const length = Math.min(READ_BLOCK, file.size - offset);
    let block: { data: string; size: number };
    try {
      block = await platform().shareRead(file.path, offset, length);
    } catch (why) {
      throw new Error(`${file.name} could not be read: ${whyText(why)}`);
    }
    // **The copy is the size the upload declared.** A file that moved under
    // the share is refused rather than sent past what the server accepted.
    if (block.size !== file.size) {
      throw new Error(`${file.name} changed since it was shared`);
    }
    if (offset > block.size) {
      throw new Error(`${file.name} is shorter than the server's offset`);
    }
    const bytes = bytesOf(block.data);
    if (bytes.length === 0) break;
    // **One read block crosses as 64 KiB frames**: the wire keeps its chunk
    // size while one IPC call serves sixteen of them.
    for (let at = 0; at < bytes.length; at += CHUNK) {
      if (offset > 0xffff_ffff) {
        throw new Error(`${file.name} is past the upload's offset range`);
      }
      const slice = bytes.subarray(at, Math.min(at + CHUNK, bytes.length));
      const frame = buildChunkFrame(uploadId, index, offset, slice);
      let sent: boolean;
      try {
        sent = await connection.sendChunk(frame);
      } catch (why) {
        if (why instanceof ChunkDrainTimeout) {
          throw new Error('the link did not drain the share in time');
        }
        throw why;
      }
      if (!sent) throw new Error('the socket closed before the share finished');
      offset += slice.length;
      onProgress({ kind: 'progress', file: index, sent: offset, total: block.size });
    }
  }
}

/**
 * Upload one share over `connection`.
 *
 * `uploadId` is the previous attempt's, when there was one: the server is
 * asked whether it still holds that upload and the send continues from its
 * offsets, or a new upload begins and the sheet is told which happened.
 */
export const uploadShare: UploadFn = async (connection, seat, files, uploadId, onProgress) => {
  if (files.length === 0) throw new Error('there is nothing to upload');
  let total = 0;
  for (const file of files) {
    if (file.size > MAX_SHARE_BYTES) {
      throw new Error(
        `${file.name} is ${file.size} bytes; one share carries at most ${MAX_SHARE_BYTES}`,
      );
    }
    const next = total + file.size;
    if (!Number.isSafeInteger(next)) {
      throw new Error(`the share's sizes cannot be added up at ${file.name}`);
    }
    total = next;
  }
  if (total > MAX_SHARE_BYTES) {
    throw new Error(
      `the share is ${Math.floor(total / (1024 * 1024))} MB; one share carries at most ${
        MAX_SHARE_BYTES / (1024 * 1024)
      } MB`,
    );
  }
  // **A server that does not hold the upload is not a failure**: a restart or
  // the grace window took it, and the share starts over.
  const attempted = uploadId !== null;
  let held: { id: number; received: number[] } | null = null;
  if (uploadId !== null) {
    try {
      held = { id: uploadId, received: await resume(connection, seat, uploadId) };
    } catch {
      held = null;
    }
  }
  const id = held !== null ? held.id : await begin(connection, seat, files);
  const received = held !== null ? held.received : files.map(() => 0);
  const resumed = held !== null;
  onProgress({
    kind: 'begin',
    upload_id: id,
    attempted,
    resumed,
    received: received.slice(),
  });
  for (let index = 0; index < files.length; index += 1) {
    const file = files[index];
    if (file === undefined) continue;
    await sendFile(connection, id, index, file, received[index] ?? 0, onProgress);
  }
  const paths = await end(connection, seat, id);
  // **One path per file.** An answer naming a different number names files
  // the prompt would not carry, or misses ones it would.
  if (paths.length !== files.length) {
    const word = files.length === 1 ? 'file' : 'files';
    throw new Error(`the server answered ${paths.length} paths for ${files.length} ${word}`);
  }
  return { paths };
};

/**
 * The prompt a share sends: the person's words, a blank line, then one
 * `file:` line per uploaded path.
 *
 * **The paths are the message.** The agent reads them with its own tools, so
 * the prompt carries no attachment and no protocol change; empty words leave
 * the file lines alone rather than opening with a blank line.
 */
export function composePrompt(text: string, paths: string[]): string {
  const lines = paths.map((path) => `file: ${path}`);
  const trimmed = text.trim();
  // **Words alone are the whole prompt**: no blank line opens or closes it, so
  // a words-only share sends exactly what the person shared.
  if (lines.length === 0) return trimmed;
  return trimmed === '' ? lines.join('\n') : [trimmed, '', ...lines].join('\n');
}

/** A byte count as the sheet draws it, in the units the limit is stated in. */
export function sizeLabel(bytes: number): string {
  if (bytes < 1024) return `${bytes} B`;
  if (bytes < 1024 * 1024) return `${(bytes / 1024).toFixed(1)} KB`;
  return `${(bytes / (1024 * 1024)).toFixed(1)} MB`;
}
