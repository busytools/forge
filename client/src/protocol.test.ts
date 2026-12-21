import { readFileSync } from 'node:fs';

import { describe, expect, it } from 'vitest';

import {
  CLIENT_VERSION,
  PROTOCOL_VERSION,
  releaseOf,
  skewMessage,
  skewOf,
  subjectFromKey,
} from './protocol';
import type { BrowserDownloadWire, BrowserFileWire, ServerMessage, SnapshotPush } from './protocol';
import { repoPath } from './repo';
import { DEFAULT_SETTINGS } from './wire/types';

/** Types are equal when each extends the other, tested structurally. */
type Equal<A, B> =
  (<T>() => T extends A ? 1 : 2) extends <T>() => T extends B ? 1 : 2 ? true : false;
/** Compiles only when `T` is `true`. */
type Expect<T extends true> = T;

/**
 * The protocol version the server declares, read out of its source.
 *
 * The two are hand-kept and neither is generated from the other, so a drift
 * between them is a pair whose stamps disagree - the footer draws the
 * server's number beside this client's, and nothing generates the two from
 * one another. Nothing else catches it: the greeting the client reads is
 * built from this same constant, so the frames on the wire carry whichever
 * value `transport.rs` holds and agree with it by construction. The one
 * place the server's copy can be read from is its source, the way
 * `wire/fleet.test.ts` reads `live.rs`.
 *
 * **The read assumes a shape, and changing it means re-checking this rather
 * than trusting a green:** the constant is still `PROTOCOL_VERSION`, still a
 * `u32`, and still one line written `pub const PROTOCOL_VERSION: u32 =
 * <digits>;`. A declaration this cannot find throws rather than answering,
 * because a pin that has stopped reading anything looks exactly like one
 * that agrees.
 */
function serverProtocolVersion(): number {
  const source = readFileSync(repoPath('crates/forge-server/src/transport.rs'), 'utf8');
  const declared = /^pub const PROTOCOL_VERSION: u32 = (\d+);$/m.exec(source);
  if (declared === null || declared[1] === undefined) {
    throw new Error(
      'transport.rs no longer declares `PROTOCOL_VERSION` in the shape this pin reads, so the ' +
        'two versions are no longer being compared',
    );
  }
  return Number(declared[1]);
}

describe('the protocol version', () => {
  /**
   * A bump on either side alone is a client that cannot connect at all, so
   * the two numbers move together or this goes red.
   */
  it("agrees with the server's", () => {
    expect(PROTOCOL_VERSION).toBe(serverProtocolVersion());
  });

  it('does not read the removed extensions subject from a store key', () => {
    expect(subjectFromKey('extensions')).toBeNull();
  });

  /**
   * The HTML and SVG document kinds and the additive anchor `html` field
   * bumped the protocol to 61; the CLI version view removal took the next
   * free number, 62; the document hand-off ask gaining a `reason` moved it
   * to 63. Two wire cuts can claim one number; the second to merge takes
   * the next free number rather than sharing it.
   */
  it('is exactly 63 after the document hand-off ask gained a reason, the next free number when two wire cuts collide', () => {
    expect(PROTOCOL_VERSION).toBe(63);
  });
});

describe('the protocol 57 wire shapes', () => {
  type SnapshotArm = Extract<ServerMessage, { kind: 'snapshot' }>;
  type FileDialogArm = Extract<ServerMessage, { kind: 'browser_file_dialog' }>;
  type DownloadArm = Extract<ServerMessage, { kind: 'browser_download' }>;

  it('lets a snapshot carry ask or push, with push exactly session or replacement', () => {
    const pushIsExact: Expect<Equal<SnapshotPush, 'session' | 'replacement'>> = true;
    expect(pushIsExact).toBe(true);
    const snapshotFields: Expect<
      Equal<Pick<SnapshotArm, 'ask' | 'push'>, { ask?: number; push?: SnapshotPush }>
    > = true;
    expect(snapshotFields).toBe(true);

    const asked: SnapshotArm = { kind: 'snapshot', subject: 'home', ask: 3, data: null };
    const pushed: SnapshotArm = {
      kind: 'snapshot',
      subject: 'home',
      push: 'replacement',
      data: null,
    };
    expect(asked.ask).toBe(3);
    expect(pushed.push).toBe('replacement');
  });

  it('narrows the browser dialog and download arms to non-optional fields', () => {
    const dialogFields: Expect<
      Equal<
        Pick<FileDialogArm, 'id' | 'tab' | 'multiple'>,
        { id: number; tab: number; multiple: boolean }
      >
    > = true;
    expect(dialogFields).toBe(true);
    const dialog: FileDialogArm = { kind: 'browser_file_dialog', id: 7, tab: 2, multiple: true };
    expect(dialog).toMatchObject({ id: 7, tab: 2, multiple: true });

    const downloadFields: Expect<
      Equal<
        Pick<DownloadArm, 'tab' | 'name' | 'data' | 'error' | 'dropped' | 'lost'>,
        BrowserDownloadWire
      >
    > = true;
    expect(downloadFields).toBe(true);
    const download: DownloadArm = {
      kind: 'browser_download',
      tab: null,
      name: 'report.pdf',
      data: null,
      error: 'this file is larger than 32 MiB',
      dropped: false,
      lost: null,
    };
    expect(download.tab).toBeNull();
    expect(download.dropped).toBe(false);
    expect(download.lost).toBeNull();

    const file: BrowserFileWire = { name: 'cv.pdf', data: 'AAEC' };
    expect(file.data).toBe('AAEC');
  });
});

/**
 * The release the client's own manifest declares, read out of it.
 *
 * The bake is a Vite define over this file, so a define pointed at some
 * other number would still produce a non-empty version and a message that
 * names the wrong build at the one moment the message matters.
 */
function clientRelease(): string {
  const source = readFileSync(new URL('../src-tauri/Cargo.toml', import.meta.url), 'utf8');
  const declared = /^version = "([^"]+)";?$/m.exec(source);
  if (declared === null || declared[1] === undefined) {
    throw new Error(
      'client/src-tauri/Cargo.toml no longer declares a `version` in the shape this pin reads, ' +
        'so the client is no longer naming its own release',
    );
  }
  return declared[1];
}

describe('the release the client names itself by', () => {
  it('is the number `just release` sets on the client half, stamped with the build', () => {
    // The stamp is the server's own shape (`+<short sha>`); the RELEASE half
    // stays the manifest's number, which is what a reinstall is named by.
    expect(releaseOf(CLIENT_VERSION)).toBe(clientRelease());
    // A build with no git to stamp from falls back to the bare release,
    // which the define documents - so either shape is a real build.
    expect(CLIENT_VERSION, 'the version is neither stamped nor bare').toMatch(
      /^[0-9.]+(\+[0-9a-f]+)?$/,
    );
  });
});

describe('the build a greeting names', () => {
  /** A greeting with the fields a skew reads, for the narrowing cases below. */
  function greeting(named: Record<string, unknown>): Parameters<typeof skewOf>[0] {
    return {
      kind: 'greeting',
      version: PROTOCOL_VERSION - 1,
      settings: DEFAULT_SETTINGS,
      ...named,
    } as unknown as Parameters<typeof skewOf>[0];
  }

  /**
   * The greeting crosses as blind JSON, so what a release is gets decided
   * here rather than in the sentence: anything else would print `v` beside
   * an object at the moment the sentence matters most.
   */
  it('reads a release only when the greeting carried a string', () => {
    expect(skewOf(greeting({ forge_version_short: { sha: 'abc' } }))?.serverVersion).toBeNull();
    expect(skewOf(greeting({ forge_version_short: '' }))?.serverVersion).toBeNull();
    expect(skewOf(greeting({}))?.serverVersion).toBeNull();
  });

  /**
   * The short stamp is the one a tight line carries, and the long one is
   * what a server that sent only it gets named by rather than nothing.
   */
  it('prefers the short stamp, and falls back to the long one', () => {
    expect(
      skewOf(
        greeting({ forge_version: '1.0.112+longsha', forge_version_short: '1.0.112+shortsha' }),
      )?.serverVersion,
    ).toBe('1.0.112+shortsha');
    expect(skewOf(greeting({ forge_version: '1.0.112+longsha' }))?.serverVersion).toBe(
      '1.0.112+longsha',
    );
  });
});

describe('what a skew says', () => {
  /**
   * The reader has to be able to tell which half is stale and what to run:
   * two protocol numbers alone name neither build and no way out.
   */
  it('names both halves and the command when the server named its build', () => {
    expect(skewMessage({ serverProtocol: 4, serverVersion: '1.0.112+abc1234' })).toBe(
      `this forge server is v1.0.112+abc1234 (protocol 4); this client is v${CLIENT_VERSION} ` +
        `(protocol ${PROTOCOL_VERSION}). In the forge checkout run \`just install\` and ` +
        'restart forge.',
    );
  });

  /**
   * An older server predates the greeting's release fields, so the common
   * case has no build to name - and a message that dropped the half it does
   * know would leave the reader with nothing.
   */
  it('names the half it knows when the server is too old to name its build', () => {
    expect(skewMessage({ serverProtocol: 3, serverVersion: null })).toBe(
      `this forge server speaks protocol 3; this client is v${CLIENT_VERSION} ` +
        `(protocol ${PROTOCOL_VERSION}). In the forge checkout run \`just install\` and ` +
        'restart forge.',
    );
  });

  /**
   * A server ahead of this client is the other direction, and the half that
   * has to move is this one: `just install` rebuilds the server, which is
   * not the stale half, so the command here is the one that updates a
   * client.
   */
  it('names this client as the half behind when the server is ahead, and its own command', () => {
    expect(
      skewMessage({ serverProtocol: PROTOCOL_VERSION + 1, serverVersion: '1.0.116+abc1234' }),
    ).toBe(
      `this forge server is v1.0.116+abc1234 (protocol ${PROTOCOL_VERSION + 1}); this client is ` +
        `v${CLIENT_VERSION} (protocol ${PROTOCOL_VERSION}). This client is the half that is ` +
        'behind: in the forge checkout run `just client-release 1.0.116` and restart the app.',
    );
  });

  /**
   * The ahead direction needs a command even when no build was named, and
   * the argument is then the release the reader has to match rather than a
   * number this side can spell.
   */
  it('gives the ahead direction a command with no build to name', () => {
    expect(skewMessage({ serverProtocol: PROTOCOL_VERSION + 1, serverVersion: null })).toBe(
      `this forge server speaks protocol ${PROTOCOL_VERSION + 1}; this client is ` +
        `v${CLIENT_VERSION} (protocol ${PROTOCOL_VERSION}). This client is the half that is ` +
        'behind: in the forge checkout run `just client-release <version>` with the release the ' +
        'server reports, and restart the app.',
    );
  });

  /**
   * A release that crossed the wire as an empty string is no build at all:
   * the sentence falls back to naming the protocol, which is the half it
   * does know, rather than printing "v".
   */
  it('treats an empty release as one that was never named', () => {
    expect(skewMessage({ serverProtocol: 3, serverVersion: '' })).toBe(
      `this forge server speaks protocol 3; this client is v${CLIENT_VERSION} ` +
        `(protocol ${PROTOCOL_VERSION}). In the forge checkout run \`just install\` and ` +
        'restart forge.',
    );
    expect(skewMessage({ serverProtocol: PROTOCOL_VERSION + 1, serverVersion: '' })).toContain(
      'this forge server speaks protocol',
    );
  });

  /**
   * One release with two protocols is one build installed twice, and the
   * fix is both halves rather than the server alone: "both" is two commands,
   * and this is the one branch where the release to hand `client-release` is
   * known.
   */
  it('calls one release speaking two protocols a mixed install, with both commands', () => {
    const release = releaseOf(CLIENT_VERSION);
    expect(skewMessage({ serverProtocol: 4, serverVersion: `${release}+abc1234` })).toBe(
      `this forge server and this client are both v${release}, but they speak protocols ` +
        `4 and ${PROTOCOL_VERSION}: a mixed install of one build. Reinstall both: in the forge ` +
        `checkout run \`just install\` and \`just client-release ${release}\`, then ` +
        'restart.',
    );
  });
});
