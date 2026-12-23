/**
 * The viewer's comment path, pure: where the document's lines are, what a
 * draft carries, and the two spellings the store takes.
 *
 * **A `placed` server landing in range places the thread; an outdated,
 * out-of-range or absent landing falls to the viewer's re-anchor by the
 * anchored line's content score, then by the row at the recorded line.** The
 * anchored identity line is the first captured line, except that a markdown
 * block opening with a code fence or a table header is scored on its first
 * content line (a fence's first non-blank code line; a table's first body
 * row), so a delimiter cannot tie blocks; the lines after the anchored line
 * are display context and are never scored. Two rows matching the anchored
 * line exactly tie; otherwise equal top (exact, dice) scores - the same exact
 * and, when exact is 0, the same dice - tie. The unique top by (exact, dice)
 * places at the row's first line. A top tie in range draws at the captured
 * line marked outdated; a top tie past the last line, or an anchor past the
 * last line with no qualifying content match, collects in the end section
 * with the reason said in words.
 *
 * **Drafts outlive the viewer.** They are held per scope, module-wide, so
 * a second hand-off that raises another document does not take unsent
 * comments on the first with it.
 */

import { renderProseTargets } from '../chat/prose';
import { anchorHash } from '../review/write';
import type { ReviewThreadRecord } from '../session/wire';
import type { ThreadPayload } from '../review/write';
import type { HtmlAnchor } from './html-types';

export { filedReviewFor, forgetFiledReview, noteFiledReview } from './filed-reviews';

/** One line of the document, numbered from one. */
interface DocLine {
  number: number;
  text: string;
}

/** One comment target of the viewer: a rendered markdown block, or a raw
 *  line of a plain-text document. */
export interface DocRow {
  /** 1-based first source line - the line a comment anchors on. */
  line: number;
  /** 1-based last source line, inclusive: the row's own span. */
  end: number;
  /** The row's source lines, as a comment's captured context, capped. */
  context: string[];
  /** The rendered HTML for a markdown row; null draws the raw line. */
  html: string | null;
  /** The raw text of a text row, drawn escaped; '' on markdown rows. */
  text: string;
}

/** How many of a row's source lines a comment captures. A block can be long
 *  and the captured lines are read again in the outdated section, so they
 *  are capped - the row's FIRST line is always among them, because that is
 *  the line the anchor names. */
const CONTEXT_CAP = 12;

/**
 * The document as its comment targets.
 *
 * **A markdown document's rows are its rendered targets**, because that is
 * what a reader points at: a paragraph or a heading, one item of a list, one
 * paragraph of a quote. Each carries the source lines it came from and the
 * blank lines it owns, and a comment can anchor at its own line (the `+`,
 * line first in its context) or at the whole target. A plain-text document
 * has no blocks, so its rows are its own lines.
 */
export function rowsOf(text: string, kind: 'markdown' | 'text'): DocRow[] {
  const lines = linesOf(text);
  if (kind === 'text') {
    return lines.map((line) => ({
      line: line.number,
      end: line.number,
      context: [line.text],
      html: null,
      text: line.text,
    }));
  }
  const blocks = renderProseTargets(text);
  const rows: DocRow[] = [];
  const first = blocks[0];
  // A document of blank lines has no rendered block at all; its lines are
  // still targets, so it draws as one raw row.
  if (first === undefined) {
    rows.push({
      line: 1,
      end: lines.length,
      context: lines.slice(0, CONTEXT_CAP).map((held) => held.text),
      html: null,
      text: lines.map((held) => held.text).join('\n'),
    });
    return rows;
  }
  // **The lines before the first block are a row of their own**, so a
  // comment placed there has somewhere to draw and the first target starts
  // at line 1. They have no rendered mark; they draw as the blank lines
  // they are.
  if (first.line > 1) {
    const leading = lines.slice(0, first.line - 1);
    rows.push({
      line: 1,
      end: first.line - 1,
      context: leading.slice(0, CONTEXT_CAP).map((held) => held.text),
      html: null,
      text: leading.map((held) => held.text).join('\n'),
    });
  }
  for (const [at, block] of blocks.entries()) {
    const next = blocks[at + 1];
    rows.push({
      line: block.line,
      // **A block owns the blank lines between it and the next one**, so a
      // comment placed there has a row to draw under. Without them a
      // document with a blank line between every paragraph has no row for
      // half its lines. The rendered span stays in `context`.
      end: next === undefined ? lines.length : Math.max(block.end, next.line - 1),
      context: lines
        .slice(block.line - 1, Math.min(block.end, block.line - 1 + CONTEXT_CAP))
        .map((held) => held.text),
      html: block.html,
      text: '',
    });
  }
  return rows;
}

/** The scope the store keys a document's threads under - the crate's
 *  `doc_scope_ref`, spelled here for the client half. */
export function docScope(path: string): string {
  return `doc:${path}`;
}

/** The document's lines, in order, blank ones kept: the numbers a comment
 *  anchors by are the raw file's, not the rendered blocks'. A file's final
 *  newline ends the last line rather than opening an empty one. */
export function linesOf(text: string): DocLine[] {
  const parts = text.split('\n');
  if (parts.length > 1 && parts[parts.length - 1] === '') parts.pop();
  return parts.map((line, at) => ({ number: at + 1, text: line }));
}

/**
 * A line comment's captured lines, the anchored line FIRST.
 *
 * The reader pressed the first captured line, never a neighbour, and the
 * anchored identity line is derived from it when the thread is scored (see
 * `placeThreads`). The lines after it are the reader's context when the
 * comment is read again.
 */
export function lineContext(lines: DocLine[], line: number): string[] {
  const at = line - 1;
  const captured: string[] = [];
  const first = lines[at];
  if (first === undefined) return captured;
  captured.push(first.text);
  for (let next = at + 1; next < lines.length && captured.length < CONTEXT_CAP; next += 1) {
    captured.push(lines[next]?.text ?? '');
  }
  return captured;
}

/** One thread as the viewer draws it: where, and whether it is stale. */
export interface DocThreadPlacement {
  thread: ReviewThreadRecord;
  /** The line it draws under now, or null when it has nowhere to draw. */
  line: number | null;
  /** The line it was written at, when the landing moved it. */
  movedFrom: number | null;
  /** Its captured line is gone or ambiguous in this version. */
  stale: boolean;
  /** Why it has nowhere to draw, when `line` is null. */
  why: string | null;
}

function normalizedLine(line: string): string {
  return line.trim().replace(/\s+/g, ' ').toLowerCase();
}

function tokenCounts(text: string): Map<string, number> {
  const counts = new Map<string, number>();
  for (const token of text.toLowerCase().match(/[\p{L}\p{N}]+/gu) ?? []) {
    counts.set(token, (counts.get(token) ?? 0) + 1);
  }
  return counts;
}

function multisetOverlap(a: Map<string, number>, b: Map<string, number>): number {
  let n = 0;
  for (const [key, count] of a) n += Math.min(count, b.get(key) ?? 0);
  return n;
}

function rowSource(row: DocRow, lines: readonly DocLine[]): string[] {
  return lines.slice(row.line - 1, row.end).map((held) => held.text);
}

interface RowScore {
  exact: number;
  dice: number;
}

const FENCE_OPEN = /^\s{0,3}(`{3,}|~{3,})/;
const FENCE_CLOSE = /^\s{0,3}(`{3,}|~{3,})\s*$/;
/** One blockquote marker level, as the raw source line carries it: a quoted
 *  fence or table strips only the opener's own quote depth, so a nested `>`
 *  stays content. The identity returned stays the raw source line. */
const BLOCKQUOTE_MARKER = /^\s{0,3}>\s?/;

function blockquoteDepth(line: string): number {
  let depth = 0;
  let rest = line;
  for (;;) {
    const next = rest.replace(BLOCKQUOTE_MARKER, '');
    if (next === rest) return depth;
    depth += 1;
    rest = next;
  }
}

function unquoted(line: string, depth: number): string {
  let rest = line;
  for (let at = 0; at < depth; at += 1) {
    const next = rest.replace(BLOCKQUOTE_MARKER, '');
    if (next === rest) break;
    rest = next;
  }
  return rest;
}

/** Whether `line` is a table delimiter row: pipes and alignment marks only,
 *  with at least one dash, so a setext heading's `---` is not a table. */
function isTableDelimiter(line: string): boolean {
  return line.includes('|') && line.includes('-') && /^[\s|:-]+$/.test(line);
}

/**
 * The line a thread is scored by, chosen from its captured context.
 *
 * Text documents always score the first captured line. A markdown block
 * opening with a code fence or a table header scores its first content line
 * instead - a fence's first non-blank code line, a table's first body row -
 * so the delimiter cannot tie every block of that shape. The lines after the
 * anchored line are display context and are never scored. A quoted block
 * strips only its opener's blockquote depth for the delimiter tests and
 * blankness, so a nested `>` stays content; the raw source line is returned
 * as the identity.
 */
function anchoredIdentity(captured: readonly string[], kind: 'markdown' | 'text'): string {
  const first = captured[0] ?? '';
  if (kind === 'text') return first;
  const depth = blockquoteDepth(first);
  const fence = FENCE_OPEN.exec(unquoted(first, depth));
  if (fence !== null) {
    const marker = fence[1] ?? '';
    const fenceChar = marker.charAt(0);
    let closeAt = captured.length;
    for (let at = 1; at < captured.length; at += 1) {
      const line = captured[at] ?? '';
      const closing = FENCE_CLOSE.exec(unquoted(line, depth))?.[1] ?? '';
      if (closing.length >= marker.length && closing.charAt(0) === fenceChar) {
        closeAt = at;
        break;
      }
    }
    const content = captured.slice(1, closeAt);
    return content.find((line) => unquoted(line, depth).trim() !== '') ?? first;
  }
  const second = captured[1];
  if (second !== undefined && isTableDelimiter(unquoted(second, depth))) {
    for (let at = 2; at < captured.length; at += 1) {
      const line = captured[at] ?? '';
      if (unquoted(line, depth).trim() !== '') return line;
    }
    return first;
  }
  return first;
}

/** Exact when the normalized identity equals one of the row's normalized
 *  source lines; otherwise raw Dice over word tokens against the row's source
 *  lines joined by a space. The lines after the anchored line are display
 *  context and are never scored. */
function scoreRow(row: DocRow, identity: string, lines: readonly DocLine[]): RowScore {
  const source = rowSource(row, lines);
  const exact = identity !== '' && source.map(normalizedLine).includes(identity) ? 1 : 0;
  const a = tokenCounts(identity);
  const b = tokenCounts(source.join(' '));
  const total =
    [...a.values()].reduce((s, n) => s + n, 0) + [...b.values()].reduce((s, n) => s + n, 0);
  // Compared raw: rounding could lift a score just under the floor to it.
  const dice = total === 0 ? 0 : (2 * multisetOverlap(a, b)) / total;
  return { exact, dice };
}

/**
 * Every thread of the document, where this version lets it draw.
 *
 * **A `placed` server landing in range places the thread; an outdated,
 * out-of-range or absent landing falls to the viewer's re-anchor by the
 * anchored line's content score, then by the row at the recorded line.** The
 * anchored identity line is the first captured line, except that a markdown
 * block opening with a code fence or a table header is scored on its first
 * content line (a fence's first non-blank code line; a table's first body
 * row), so a delimiter cannot tie blocks; the lines after the anchored line
 * are display context and are never scored. Two rows matching the anchored
 * line exactly tie; otherwise equal top (exact, dice) scores - the same exact
 * and, when exact is 0, the same dice - tie. A landing in range draws where
 * it says, naming the line it moved from. A thread the revision left behind
 * draws at the unique top-scoring row's first line, or the row holding its
 * recorded line when no row qualifies. A top tie in range draws at the
 * captured line marked outdated; a top tie past the last line, or an anchor
 * past the last line with no qualifying content match, collects in the end
 * section with the reason said in words.
 */
export function placeThreads(
  threads: ReviewThreadRecord[],
  rows: readonly DocRow[],
  lines: readonly DocLine[],
  kind: 'markdown' | 'text' = 'markdown',
): DocThreadPlacement[] {
  const lineCount = lines.length;
  const pastEnd = (thread: ReviewThreadRecord, captured: number): DocThreadPlacement => ({
    thread,
    line: null,
    movedFrom: null,
    stale: true,
    why: `line ${captured} is past this version's ${lineCount} lines`,
  });
  return threads.map((thread) => {
    const resolution = thread.resolution;
    if (resolution?.state === 'placed' && resolution.line >= 1 && resolution.line <= lineCount) {
      return {
        thread,
        line: resolution.line,
        movedFrom: resolution.moved_from,
        stale: false,
        why: null,
      };
    }
    const captured = thread.anchor.line;
    const identity = normalizedLine(anchoredIdentity(thread.anchor.context, kind));
    const scored = rows
      .map((row) => ({ row, ...scoreRow(row, identity, lines) }))
      .filter((entry) => entry.exact >= 1 || entry.dice >= 0.5)
      .sort((a, b) => b.exact - a.exact || b.dice - a.dice || a.row.line - b.row.line);
    const best = scored[0];
    if (best !== undefined) {
      const next = scored[1];
      const tied =
        next !== undefined &&
        next.exact === best.exact &&
        (best.exact === 1 || next.dice === best.dice);
      if (!tied) {
        return {
          thread,
          line: best.row.line,
          movedFrom: best.row.line === captured ? null : captured,
          stale: false,
          why: null,
        };
      }
      if (captured >= 1 && captured <= lineCount) {
        return { thread, line: captured, movedFrom: null, stale: true, why: null };
      }
      return pastEnd(thread, captured);
    }
    if (captured >= 1 && captured <= lineCount) {
      const row = rows.find((candidate) => captured >= candidate.line && captured <= candidate.end);
      if (row !== undefined) {
        return {
          thread,
          line: row.line,
          movedFrom: row.line === captured ? null : captured,
          stale: false,
          why: null,
        };
      }
    }
    return pastEnd(thread, captured);
  });
}

/** One unsent comment, as the viewer holds it before the finish files it. */
export interface DocDraft {
  id: string;
  line: number;
  text: string;
  /** The lines around the anchor, captured at compose time. */
  context: string[];
  /** The hybrid anchor an HTML/SVG draft carries; absent on markdown/text. */
  html?: HtmlAnchor;
}

/**
 * The drafts, per scope. **Module-wide on purpose**: the route's state is
 * rebuilt when a second hand-off moves the viewer to another document, and
 * a map here is what keeps the first document's unsent comments until
 * their finish files them.
 */
const drafts = new Map<string, DocDraft[]>();

export function draftsFor(scope: string): DocDraft[] {
  return drafts.get(scope) ?? [];
}

export function addDraft(scope: string, draft: DocDraft): void {
  drafts.set(scope, [...draftsFor(scope), draft]);
}

/** Replace one draft's words; the id - and so its stored thread - stays. */
export function editDraftText(scope: string, id: string, text: string): DocDraft | null {
  const at = draftsFor(scope);
  const found = at.find((draft) => draft.id === id);
  if (found === undefined) return null;
  const next = { ...found, text };
  drafts.set(
    scope,
    at.map((draft) => (draft.id === id ? next : draft)),
  );
  return next;
}

/** Clear the drafts a finish filed; the ids are the only ones that went. */
export function clearDrafts(scope: string, ids: string[]): void {
  const gone = new Set(ids);
  drafts.set(
    scope,
    draftsFor(scope).filter((draft) => !gone.has(draft.id)),
  );
}

/** One draft as the store's own thread shape, anchored to the document.
 *
 *  A markdown or text draft's `content_hash` hashes the first captured line -
 *  for a fence or table block that is the fence opener or table header - and
 *  the server's document resolver re-finds it by that hash; the viewer's own
 *  re-find scoring uses the anchored identity line described above (the first
 *  content line for a fence or table block). An HTML or SVG draft hashes its
 *  `html.key` (else its quote) and the client places it by key, then by scored
 *  quote; the server skips document placement for those kinds. */
export function docThread(draft: DocDraft, path: string): ThreadPayload {
  const html = draft.html;
  const anchor: ThreadPayload['anchor'] =
    html === undefined
      ? {
          path,
          side: 'New',
          line: draft.line,
          content_hash: anchorHash(draft.context[0] ?? '').toString(),
          context: draft.context,
          base_ref: docScope(path),
        }
      : {
          path,
          side: 'New',
          line: draft.line,
          content_hash: anchorHash(
            html.key !== null && html.key.trim() !== '' ? html.key : html.quote,
          ).toString(),
          context: [html.quote],
          base_ref: docScope(path),
          html,
        };
  return {
    id: draft.id,
    anchor,
    comments: [{ author: 'User', text: draft.text, at: '', review_id: null }],
    status: 'Open',
    created_at: '',
    updated_at: '',
    commit: null,
  };
}

/** The resolved scope a hand-off's viewer read landed on: a route may spell a
 *  relative path while the read answers the absolute one. */
const handoffScopes = new Map<string, string>();

export function noteHandoffScope(handoff: string, scope: string): void {
  handoffScopes.set(handoff, scope);
}

export function scopeForHandoff(handoff: string): string | null {
  return handoffScopes.get(handoff) ?? null;
}

/** The scope whose drafts belong to a document path: the exact scope when
 *  the path is the resolved one, else the one scope whose path ends with the
 *  route's spelling (`/private` prefix-insensitive, the read's own rule). A
 *  path matching several scopes resolves nothing rather than filing another
 *  document's drafts. */
export function draftScopeFor(path: string): string | null {
  const exact = docScope(path);
  if (draftsFor(exact).length > 0) return exact;
  const bare = (held: string): string =>
    held.startsWith('/private/') ? held.slice('/private'.length) : held;
  const matches = [...drafts.keys()].filter((scope) => {
    if (draftsFor(scope).length === 0) return false;
    const held = bare(scope.slice('doc:'.length));
    return held === bare(path) || held.endsWith(`/${path}`);
  });
  return matches.length === 1 ? (matches[0] ?? null) : null;
}
