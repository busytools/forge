import { afterEach, describe, expect, it, vi } from 'vitest';

import { setPlatform } from '../platform';
import { fakePlatform } from '../platform/testing';
import type { Command } from '../protocol';
import { ChunkDrainTimeout, type Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import { MAX_SHARE_BYTES, uploadShare, type SharedFile, type ShareProgress } from './upload';

const SLOT: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
const CHUNK = 64 * 1024;
const READ_BLOCK = 1024 * 1024;

/** A base64 of one chunk's bytes. */
function b64(bytes: Uint8Array | number[]): string {
  let binary = '';
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}

/** One chunk frame's header fields and payload. */
function chunkOf(frame: Uint8Array): {
  tag: number;
  uploadId: number;
  file: number;
  offset: number;
  bytes: Uint8Array;
} {
  const view = new DataView(frame.buffer, frame.byteOffset, frame.byteLength);
  return {
    tag: frame[0] ?? -1,
    uploadId: Number(view.getBigUint64(1, true)),
    file: view.getUint16(9, true),
    offset: view.getUint32(11, true),
    bytes: frame.slice(15),
  };
}

function sharedFile(name: string, size: number, overrides: Partial<SharedFile> = {}): SharedFile {
  return {
    path: `/cache/share/${name}`,
    name,
    size,
    mime: null,
    ...overrides,
  };
}

type Reply = (command: Record<string, unknown>) => unknown;

/** A connection and platform for one upload over the page socket. */
function harness(
  options: {
    shareRead?: (
      path: string,
      offset: number,
      length: number,
    ) => Promise<{ data: string; size: number }>;
    replies?: Record<string, Reply>;
    sendChunk?: (bytes: Uint8Array) => Promise<boolean>;
  } = {},
) {
  const dispatched: { variant: string; body: Record<string, unknown> }[] = [];
  const chunks: Uint8Array[] = [];
  const connection = {
    dispatch(command: Command): Promise<unknown> {
      const variant = typeof command === 'string' ? command : (Object.keys(command)[0] ?? '');
      const body = typeof command === 'string' ? {} : (command[variant] ?? {});
      dispatched.push({ variant, body });
      const reply = options.replies?.[variant];
      if (reply === undefined) return Promise.resolve(null);
      return Promise.resolve(reply(body));
    },
    sendChunk(bytes: Uint8Array): Promise<boolean> {
      chunks.push(bytes);
      return options.sendChunk ? options.sendChunk(bytes) : Promise.resolve(true);
    },
  } as unknown as Connection;
  const platform = fakePlatform(
    options.shareRead === undefined ? {} : { shareRead: options.shareRead },
  );
  setPlatform(platform);
  return { connection, dispatched, chunks, platform };
}

/** One byte-array fixture as base64 chunks from its offsets. */
function readerFor(data: Uint8Array) {
  return (path: string, offset: number, length: number) => {
    void path;
    return Promise.resolve({
      data: b64(data.subarray(offset, offset + length)),
      size: data.length,
    });
  };
}

afterEach(() => {
  setPlatform(null);
});

describe('uploadShare', () => {
  /**
   * **The whole lifecycle**: begin, the chunk at its offset, end, and the
   * paths the server answered. The chunk's header is the correlation the
   * server checks, so its endianness and field order are pinned here.
   */
  it('begins, chunks the file and ends with the answered paths', async () => {
    const data = new Uint8Array([104, 105]);
    const file = sharedFile('a.bin', data.length);
    const uploadId = 0x0102030405;
    const { connection, dispatched, chunks } = harness({
      shareRead: readerFor(data),
      replies: {
        file_upload_begin: () => ({ upload_id: uploadId, paths: ['/inbox/a.bin'] }),
        file_upload_end: () => ({ paths: ['/inbox/a.bin'] }),
      },
    });
    const progress: ShareProgress[] = [];

    const answer = await uploadShare(connection, SLOT, [file], null, (update) =>
      progress.push(update),
    );

    expect(answer).toEqual({ paths: ['/inbox/a.bin'] });
    expect(dispatched.map((call) => call.variant)).toEqual([
      'file_upload_begin',
      'file_upload_end',
    ]);
    expect(dispatched[0]?.body).toEqual({
      key: SLOT,
      files: [{ name: 'a.bin', size: 2, mime: null }],
    });
    expect(dispatched[1]?.body).toEqual({ key: SLOT, upload_id: uploadId });
    expect(chunks).toHaveLength(1);
    expect([...(chunks[0] ?? [])]).toEqual([6, 5, 4, 3, 2, 1, 0, 0, 0, 0, 0, 0, 0, 0, 0, 104, 105]);
    expect(progress).toEqual([
      {
        kind: 'begin',
        upload_id: uploadId,
        attempted: false,
        resumed: false,
        received: [0],
      },
      { kind: 'progress', file: 0, sent: 2, total: 2 },
    ]);
  });

  /** Two files cross under their own indexes in one upload. */
  it('chunks each file at its own index', async () => {
    const first = new Uint8Array([97, 98, 99]);
    const second = new Uint8Array([100, 101, 102]);
    const { connection, chunks } = harness({
      shareRead: (path, offset, length) =>
        readerFor(path.endsWith('b.bin') ? second : first)(path, offset, length),
      replies: {
        file_upload_begin: () => ({ upload_id: 7, paths: ['/inbox/a.bin', '/inbox/b.bin'] }),
        file_upload_end: () => ({ paths: ['/inbox/a.bin', '/inbox/b.bin'] }),
      },
    });
    const progress: ShareProgress[] = [];

    await uploadShare(
      connection,
      SLOT,
      [sharedFile('a.bin', 3), sharedFile('b.bin', 3)],
      null,
      (update) => progress.push(update),
    );

    expect(
      chunks.map(chunkOf).map((frame) => [frame.file, frame.offset, [...frame.bytes]]),
    ).toEqual([
      [0, 0, [97, 98, 99]],
      [1, 0, [100, 101, 102]],
    ]);
    expect(progress[0]).toEqual({
      kind: 'begin',
      upload_id: 7,
      attempted: false,
      resumed: false,
      received: [0, 0],
    });
    expect(progress.slice(1)).toEqual([
      { kind: 'progress', file: 0, sent: 3, total: 3 },
      { kind: 'progress', file: 1, sent: 3, total: 3 },
    ]);
  });

  /** **A retry resumes from the server's offset** instead of re-sending bytes. */
  it('resumes from the offsets a held upload answers', async () => {
    const data = new Uint8Array([104, 101, 108, 108, 111]);
    const { connection, dispatched, chunks } = harness({
      shareRead: (path, offset, length) => {
        expect(path).toBe('/cache/share/a.bin');
        expect(offset).toBe(3);
        expect(length).toBe(2);
        return Promise.resolve({ data: b64(data.subarray(3, 5)), size: data.length });
      },
      replies: {
        file_upload_resume: () => ({ paths: ['/inbox/a.bin'], received: [3] }),
        file_upload_end: () => ({ paths: ['/inbox/a.bin'] }),
      },
    });
    const progress: ShareProgress[] = [];

    await uploadShare(connection, SLOT, [sharedFile('a.bin', data.length)], 7, (update) =>
      progress.push(update),
    );

    expect(dispatched.map((call) => call.variant)).toEqual([
      'file_upload_resume',
      'file_upload_end',
    ]);
    expect(dispatched[0]?.body).toEqual({ key: SLOT, upload_id: 7 });
    const frame = chunkOf(chunks[0] ?? new Uint8Array());
    expect([frame.uploadId, frame.file, frame.offset, [...frame.bytes]]).toEqual([
      7,
      0,
      3,
      [108, 111],
    ]);
    expect(progress).toEqual([
      { kind: 'begin', upload_id: 7, attempted: true, resumed: true, received: [3] },
      { kind: 'progress', file: 0, sent: 5, total: 5 },
    ]);
  });

  /** A resume that answers no offsets still resumes the same id from zero. */
  it('resumes from zero when the answer names no offsets', async () => {
    const data = new Uint8Array([97]);
    const { connection, chunks } = harness({
      shareRead: readerFor(data),
      replies: {
        file_upload_resume: () => ({ paths: ['/inbox/a.bin'] }),
        file_upload_end: () => ({ paths: ['/inbox/a.bin'] }),
      },
    });
    const progress: ShareProgress[] = [];

    await uploadShare(connection, SLOT, [sharedFile('a.bin', 1)], 5, (update) =>
      progress.push(update),
    );

    expect(progress[0]).toEqual({
      kind: 'begin',
      upload_id: 5,
      attempted: true,
      resumed: true,
      received: [],
    });
    expect(chunkOf(chunks[0] ?? new Uint8Array()).offset).toBe(0);
  });

  /** A refused resume is not a failure: a new upload starts from zero. */
  it('begins anew when the resume is refused', async () => {
    const data = new Uint8Array([97, 98]);
    const { connection, dispatched, chunks } = harness({
      shareRead: readerFor(data),
      replies: {
        file_upload_resume: () => 'that upload is unknown or expired; start it again',
        file_upload_begin: () => ({ upload_id: 11, paths: ['/inbox/a.bin'] }),
        file_upload_end: () => ({ paths: ['/inbox/a.bin'] }),
      },
    });
    const progress: ShareProgress[] = [];

    await uploadShare(connection, SLOT, [sharedFile('a.bin', 2)], 9, (update) =>
      progress.push(update),
    );

    expect(dispatched.map((call) => call.variant)).toEqual([
      'file_upload_resume',
      'file_upload_begin',
      'file_upload_end',
    ]);
    expect(dispatched[1]?.body).toEqual({
      key: SLOT,
      files: [{ name: 'a.bin', size: 2, mime: null }],
    });
    const frame = chunkOf(chunks[0] ?? new Uint8Array());
    expect([frame.uploadId, frame.offset, [...frame.bytes]]).toEqual([11, 0, [97, 98]]);
    expect(progress[0]).toEqual({
      kind: 'begin',
      upload_id: 11,
      attempted: true,
      resumed: false,
      received: [0],
    });
  });

  /**
   * **One block read serves every 64 KiB frame of that block, each awaited
   * before the next is written.** An unbounded post would hold a whole share
   * in the socket's queue.
   */
  it('reads a >64 KiB file in one shareRead and awaits each 64 KiB frame write', async () => {
    const size = CHUNK * 2 + 5;
    const data = new Uint8Array(size).fill(7);
    const reads: { offset: number; length: number }[] = [];
    const pending: { resolve: (sent: boolean) => void }[] = [];
    const { connection, chunks } = harness({
      shareRead: (path, offset, length) => {
        void path;
        reads.push({ offset, length });
        return Promise.resolve({
          data: b64(data.subarray(offset, offset + length)),
          size,
        });
      },
      replies: {
        file_upload_begin: () => ({ upload_id: 7, paths: ['/inbox/large.bin'] }),
        file_upload_end: () => ({ paths: ['/inbox/large.bin'] }),
      },
      sendChunk: () =>
        new Promise<boolean>((resolve) => {
          pending.push({ resolve });
        }),
    });
    const progress: ShareProgress[] = [];
    const running = uploadShare(connection, SLOT, [sharedFile('large.bin', size)], null, (update) =>
      progress.push(update),
    );

    await vi.waitFor(() => expect(chunks).toHaveLength(1));
    expect(reads).toEqual([{ offset: 0, length: size }]);
    await new Promise((resolve) => setTimeout(resolve, 0));
    expect(chunks, 'the next frame waits for the first write').toHaveLength(1);
    pending.shift()?.resolve(true);

    await vi.waitFor(() => expect(chunks).toHaveLength(2));
    expect(reads, 'the block covers every frame without another read').toEqual([
      { offset: 0, length: size },
    ]);
    pending.shift()?.resolve(true);

    await vi.waitFor(() => expect(chunks).toHaveLength(3));
    pending.shift()?.resolve(true);
    await running;

    expect(chunks.map(chunkOf).map((frame) => [frame.offset, frame.bytes.length])).toEqual([
      [0, CHUNK],
      [CHUNK, CHUNK],
      [CHUNK * 2, 5],
    ]);
    expect(progress.slice(1)).toEqual([
      { kind: 'progress', file: 0, sent: CHUNK, total: size },
      { kind: 'progress', file: 0, sent: CHUNK * 2, total: size },
      { kind: 'progress', file: 0, sent: size, total: size },
    ]);
  });

  /** **One IPC read serves a 1 MiB block**, sliced into 64 KiB socket frames. */
  it('reads a 1 MiB block once and slices it into 64 KiB frames', async () => {
    const size = READ_BLOCK + 5;
    const data = new Uint8Array(size);
    for (let at = 0; at < size; at += 1) data[at] = at % 251;
    const reads: { offset: number; length: number }[] = [];
    const { connection, chunks } = harness({
      shareRead: (path, offset, length) => {
        void path;
        reads.push({ offset, length });
        return Promise.resolve({
          data: b64(data.subarray(offset, offset + length)),
          size,
        });
      },
      replies: {
        file_upload_begin: () => ({ upload_id: 9, paths: ['/inbox/big.bin'] }),
        file_upload_end: () => ({ paths: ['/inbox/big.bin'] }),
      },
    });
    const progress: ShareProgress[] = [];

    await uploadShare(connection, SLOT, [sharedFile('big.bin', size)], null, (update) =>
      progress.push(update),
    );

    expect(reads).toEqual([
      { offset: 0, length: READ_BLOCK },
      { offset: READ_BLOCK, length: 5 },
    ]);
    const frames = chunks.map(chunkOf);
    expect(frames).toHaveLength(17);
    expect(
      frames.every((frame) => frame.tag === 6 && frame.uploadId === 9 && frame.file === 0),
    ).toBe(true);
    expect(frames.map((frame) => frame.offset)).toEqual([
      ...Array.from({ length: 16 }, (_, index) => index * CHUNK),
      READ_BLOCK,
    ]);
    expect(frames.slice(0, 16).every((frame) => frame.bytes.length === CHUNK)).toBe(true);
    expect(frames.slice(16).map((frame) => [...frame.bytes])).toEqual([
      [...data.subarray(READ_BLOCK)],
    ]);
    expect(progress.slice(1)).toEqual([
      ...Array.from({ length: 16 }, (_, index) => ({
        kind: 'progress',
        file: 0,
        sent: (index + 1) * CHUNK,
        total: size,
      })),
      { kind: 'progress', file: 0, sent: size, total: size },
    ]);
  });

  it('fails when the socket closes before a chunk is sent', async () => {
    const data = new Uint8Array([97]);
    const { connection, dispatched } = harness({
      shareRead: readerFor(data),
      replies: {
        file_upload_begin: () => ({ upload_id: 7, paths: ['/inbox/a.bin'] }),
        file_upload_end: () => ({ paths: ['/inbox/a.bin'] }),
      },
      sendChunk: () => Promise.resolve(false),
    });

    await expect(
      uploadShare(connection, SLOT, [sharedFile('a.bin', 1)], null, () => {}),
    ).rejects.toThrow('the socket closed before the share finished');
    expect(dispatched.map((call) => call.variant)).toEqual(['file_upload_begin']);
  });

  it('fails with a drain wording when the link stops draining the chunk', async () => {
    const data = new Uint8Array([97]);
    const { connection, dispatched } = harness({
      shareRead: readerFor(data),
      replies: {
        file_upload_begin: () => ({ upload_id: 7, paths: ['/inbox/a.bin'] }),
        file_upload_end: () => ({ paths: ['/inbox/a.bin'] }),
      },
      sendChunk: () => Promise.reject(new ChunkDrainTimeout()),
    });

    await expect(
      uploadShare(connection, SLOT, [sharedFile('a.bin', 1)], null, () => {}),
    ).rejects.toThrow('the link did not drain the share in time');
    expect(dispatched.map((call) => call.variant)).toEqual(['file_upload_begin']);
  });

  it('answers a refused begin with the server sentence', async () => {
    const { connection, dispatched } = harness({
      replies: { file_upload_begin: () => 'the share is over the limit' },
    });

    await expect(
      uploadShare(connection, SLOT, [sharedFile('big.bin', 1)], null, () => {}),
    ).rejects.toThrow('the share is over the limit');
    expect(dispatched.map((call) => call.variant)).toEqual(['file_upload_begin']);
  });

  it('refuses a reply that answered nothing or something unexpected', async () => {
    const nothing = harness({ replies: { file_upload_begin: () => null } });
    await expect(
      uploadShare(nothing.connection, SLOT, [sharedFile('a.bin', 1)], null, () => {}),
    ).rejects.toThrow('the server answered nothing');

    const unexpected = harness({ replies: { file_upload_begin: () => 7 } });
    await expect(
      uploadShare(unexpected.connection, SLOT, [sharedFile('a.bin', 1)], null, () => {}),
    ).rejects.toThrow('the server answered something unexpected: 7');
  });

  it('refuses an answered upload id that is not a number', async () => {
    const { connection } = harness({ replies: { file_upload_begin: () => ({}) } });

    await expect(
      uploadShare(connection, SLOT, [sharedFile('a.bin', 1)], null, () => {}),
    ).rejects.toThrow("the server's answer named no upload");
  });

  it('refuses a file that changed since it was shared', async () => {
    const declared = new Uint8Array([97, 98, 99, 100]);
    const { connection } = harness({
      shareRead: () => Promise.resolve({ data: b64([97, 98, 99, 100, 101, 102]), size: 6 }),
      replies: {
        file_upload_begin: () => ({ upload_id: 7 }),
        file_upload_end: () => ({ paths: ['/inbox/a.bin'] }),
      },
    });

    await expect(
      uploadShare(connection, SLOT, [sharedFile('a.bin', declared.length)], null, () => {}),
    ).rejects.toThrow('a.bin changed since it was shared');
  });

  it("refuses a server offset past the file's end", async () => {
    const { connection, dispatched } = harness({
      replies: {
        file_upload_resume: () => ({ received: [5] }),
        file_upload_end: () => ({ paths: ['/inbox/a.bin'] }),
      },
    });

    await expect(
      uploadShare(connection, SLOT, [sharedFile('a.bin', 3)], 7, () => {}),
    ).rejects.toThrow("a.bin is shorter than the server's offset");
    expect(dispatched.map((call) => call.variant)).toEqual(['file_upload_resume']);
  });

  it('refuses an end that answers the wrong number of paths', async () => {
    const data = new Uint8Array([97, 98]);
    const { connection } = harness({
      shareRead: readerFor(data),
      replies: {
        file_upload_begin: () => ({ upload_id: 7 }),
        file_upload_end: () => ({ paths: ['/inbox/a.jpg', '/inbox/b.jpg'] }),
      },
    });

    await expect(
      uploadShare(connection, SLOT, [sharedFile('a.bin', 2)], null, () => {}),
    ).rejects.toThrow('the server answered 2 paths for 1 file');
  });

  it('refuses missing and non-string paths', async () => {
    const data = new Uint8Array([97]);
    const missing = harness({
      shareRead: readerFor(data),
      replies: {
        file_upload_begin: () => ({ upload_id: 7 }),
        file_upload_end: () => ({}),
      },
    });
    await expect(
      uploadShare(missing.connection, SLOT, [sharedFile('a.bin', 1)], null, () => {}),
    ).rejects.toThrow("the server's answer named no paths");

    const nonString = harness({
      shareRead: readerFor(data),
      replies: {
        file_upload_begin: () => ({ upload_id: 7 }),
        file_upload_end: () => ({ paths: ['/inbox/a.bin', 1] }),
      },
    });
    await expect(
      uploadShare(nonString.connection, SLOT, [sharedFile('a.bin', 1)], null, () => {}),
    ).rejects.toThrow("the server's paths carried a non-string: 1");
  });

  it('refuses a share past the per-file and total caps before any command', async () => {
    const { connection, dispatched } = harness();

    await expect(
      uploadShare(connection, SLOT, [sharedFile('big.bin', MAX_SHARE_BYTES + 1)], null, () => {}),
    ).rejects.toThrow(
      `big.bin is ${MAX_SHARE_BYTES + 1} bytes; one share carries at most ${MAX_SHARE_BYTES}`,
    );
    await expect(
      uploadShare(
        connection,
        SLOT,
        [sharedFile('a.bin', 150 * 1024 * 1024), sharedFile('b.bin', 150 * 1024 * 1024)],
        null,
        () => {},
      ),
    ).rejects.toThrow('the share is 300 MB; one share carries at most 200 MB');
    expect(dispatched).toEqual([]);
  });

  it('refuses a share with no files', async () => {
    const { connection, dispatched } = harness();

    await expect(uploadShare(connection, SLOT, [], null, () => {})).rejects.toThrow(
      'there is nothing to upload',
    );
    expect(dispatched).toEqual([]);
  });
});
