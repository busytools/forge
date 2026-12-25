/**
 * The document page's test socket: what a mounted page reads, and the
 * answers a test scripts it with.
 */

import { flushSync } from 'svelte';

import type { Ask } from '../composer/wire';
import type { DocumentKind, ServerMessage } from '../protocol';
import type { Connection, ConnectionStatus } from '../socket';
import type { SessionSlot } from '../wire/types';

export const SLOT: SessionSlot = { org: 'Busytools', project: 'forge', label: 'orchestrator' };
export const PATH = '/proj/docs/plan.md';

/** A document hand-off ask the page tests park. */
export function documentAsk(
  id = 'h-1',
  reason = 'Read the plan and approve it or send it back with what is off.',
  path = PATH,
): Ask {
  return {
    kind: 'document_hand_off',
    request: { id, path, reviewable: true, reason },
  };
}

/** What the server answers a read with. */
export type DocAnswer =
  | {
      kind: 'landed';
      document_kind: DocumentKind;
      bytes: Uint8Array;
      reviewable?: boolean;
      content_hash?: string;
      threads?: unknown[];
      reviews?: unknown[];
    }
  | { kind: 'refused'; why: string }
  | { kind: 'silent' };

interface FakeDoc {
  connection: Connection;
  /** Every read asked for, in order. */
  reads: { slot: SessionSlot; path: string; reviewable: boolean }[];
  /** Every command dispatched through the page, in order. */
  sent: unknown[];
  /** How the next submit (a reply-carrying command) answers. */
  submitAnswer: { body: unknown } | { reject: string };
  /** Why the next answer command is refused, consumed once. */
  answerReject: string | null;
  /** Why the next answer command is refused by the SOCKET, consumed once -
   *  the fire-and-forget path, which answers with an error frame rather
   *  than a rejected dispatch. */
  answerRefusal: string | null;
  /** Say something to the page, as the server would. */
  emit(message: ServerMessage): void;
}

/**
 * The server's commentable set, mirrored from
 * `crates/forge-env/src/documents.rs` (`TEXT_EXTENSIONS`): the double
 * has to answer what the server answers, or a test proves a hand-off
 * behaviour the binary does not have.
 */
export const TEXT_EXTENSIONS = new Set([
  'rs',
  'ts',
  'mts',
  'cts',
  'tsx',
  'js',
  'mjs',
  'cjs',
  'jsx',
  'svelte',
  'py',
  'go',
  'json',
  'toml',
  'yaml',
  'yml',
  'sh',
  'bash',
  'zsh',
  'css',
  'xml',
  'sql',
  'kt',
  'kts',
  'md',
  'markdown',
  'ini',
  'txt',
]);

/**
 * Whether the server would call this kind reviewable - the read's own
 * answer, so the double says what the server says and not what the caller
 * asked for. A markdown or text document is reviewable whoever opened it;
 * a kind in the extension set is reviewable; a PDF, an image or an
 * extensionless file opens read-only.
 */
export function reviewableKind(kind: DocumentKind): boolean {
  if (kind === 'markdown' || kind === 'text' || kind === 'html' || kind === 'svg') return true;
  return typeof kind === 'object' && TEXT_EXTENSIONS.has(kind.other);
}

/** Bytes as a document read carries them. */
export function enc(text: string): Uint8Array {
  return new TextEncoder().encode(text);
}

/** The button whose trimmed text is `text`. */
export function buttonByText(text: string): HTMLButtonElement {
  const found = [...document.querySelectorAll('button')].find(
    (button) => button.textContent?.trim() === text,
  );
  if (!(found instanceof HTMLButtonElement)) throw new Error(`no button reads "${text}"`);
  return found;
}

/** The comment target whose rendered text contains `text`. */
export function blockTarget(text: string): HTMLElement {
  const found = [...document.querySelectorAll('.doc-block')].find((block) =>
    block.textContent?.includes(text),
  );
  if (!(found instanceof HTMLElement)) throw new Error(`no block reads "${text}"`);
  return found;
}

/** Press the comment button and settle the submit. */
export function submitComment(): void {
  buttonByText('comment').click();
  flushSync();
}

/**
 * Open a comment target's composer, write one comment and press comment.
 * `target` is a block whose rendered text contains the string, or the element to click directly.
 */
export function commentOn(target: string | HTMLElement | null | undefined, text: string): void {
  const element = typeof target === 'string' ? blockTarget(target) : target;
  element?.click();
  flushSync();
  const box = document.querySelector('textarea');
  if (!(box instanceof HTMLTextAreaElement)) throw new Error('no composer');
  box.value = text;
  box.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
  submitComment();
}

/**
 * A keydown event as the page's keyboard flows construct one: bubbling and
 * cancelable unless the caller says otherwise.
 */
export function keydown(init: KeyboardEventInit = {}): KeyboardEvent {
  return new KeyboardEvent('keydown', { bubbles: true, cancelable: true, ...init });
}

/**
 * A landed markdown read: the default three-line body and hash, with any field
 * the caller overrides.
 */
export function markdownDoc(
  over: {
    bytes?: Uint8Array;
    reviewable?: boolean;
    content_hash?: string;
    threads?: unknown[];
    reviews?: unknown[];
  } = {},
): Extract<DocAnswer, { kind: 'landed' }> {
  return {
    kind: 'landed',
    document_kind: 'markdown',
    bytes: enc('# hi\nline two\nline three'),
    reviewable: true,
    content_hash: '42',
    ...over,
  };
}

/**
 * A socket that answers every read with `answer`. The answer is emitted
 * synchronously inside `readDocument`, which is safe because the watcher
 * registers its listener before it asks.
 */
export function fakeDoc(answer: DocAnswer): FakeDoc {
  const listeners = new Set<(message: ServerMessage) => void>();
  const reads: { slot: SessionSlot; path: string; reviewable: boolean }[] = [];
  const sent: unknown[] = [];
  const emit = (message: ServerMessage): void => {
    for (const fn of [...listeners]) fn(message);
  };
  const held: FakeDoc = {
    connection: undefined as unknown as Connection,
    reads,
    sent,
    emit,
    submitAnswer: { body: { id: 'r1', number: 1, summary: null, created_at: 'x' } },
    answerReject: null,
    answerRefusal: null,
  };
  const connection = {
    readDocument(slot: SessionSlot, asked: string, reviewable: boolean): boolean {
      reads.push({ slot, path: asked, reviewable });
      if (answer.kind === 'landed') {
        emit({
          kind: 'document_read',
          session: slot,
          path: asked,
          document_kind: answer.document_kind,
          bytes: base64Of(answer.bytes),
          reviewable: answer.reviewable ?? reviewableKind(answer.document_kind),
          content_hash: answer.content_hash ?? '0',
          threads: answer.threads ?? [],
          reviews: answer.reviews ?? [],
        });
      } else if (answer.kind === 'refused') {
        emit({ kind: 'error', what: 'document_read', why: answer.why, seat: slot });
      }
      return true;
    },
    onMessage(fn: (message: ServerMessage) => void) {
      listeners.add(fn);
      return () => listeners.delete(fn);
    },
    onStatus(_fn: (status: ConnectionStatus) => void) {
      return () => {};
    },
    status: (): ConnectionStatus => 'open',
    // The page reads the greeting's dictation axes for the panel's defaults;
    // a fake with none answers as an install that only set `forge.toml`.
    settings: () => null,
    // A submit answers through a reply, as the server does; everything else
    // the page sends answers the crossing, `null` inside.
    dispatch(command: unknown): Promise<unknown> {
      sent.push(command);
      const variant = Object.keys(command as Record<string, unknown>)[0];
      if (variant === 'answer_document_hand_off' && held.answerReject !== null) {
        const why = held.answerReject;
        held.answerReject = null;
        return Promise.reject(new Error(why));
      }
      if (variant === 'answer_document_hand_off' && held.answerRefusal !== null) {
        const why = held.answerRefusal;
        held.answerRefusal = null;
        const answered = (command as { answer_document_hand_off?: { key?: SessionSlot } })
          .answer_document_hand_off;
        emit({
          kind: 'error',
          what: 'respond_document_hand_off',
          why,
          seat: answered?.key ?? SLOT,
        });
        return Promise.resolve(null);
      }
      if (variant !== 'submit_review') return Promise.resolve(null);
      if ('reject' in held.submitAnswer) {
        return Promise.reject(new Error(held.submitAnswer.reject));
      }
      return Promise.resolve(held.submitAnswer.body);
    },
  } as unknown as Connection;
  held.connection = connection;
  return held;
}

/** Bytes as the wire carries them. */
function base64Of(bytes: Uint8Array): string {
  let binary = '';
  for (const byte of bytes) binary += String.fromCharCode(byte);
  return btoa(binary);
}
