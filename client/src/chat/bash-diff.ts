/**
 * A Bash call's edit diff, read off the call's result record.
 *
 * The engine attaches `bashEditDiff` to a foreground Bash call that changed
 * files through the shell: the listed files and their hunks, how many changed
 * files it did not list, and the edge flags for a skipped or unavailable
 * diff. The record is opaque JSON on the wire, so every field is validated
 * here and a malformed record answers `null` rather than throwing - the
 * call's output still draws.
 */

import { formatOf } from '../format/policy';

/** One line of a hunk: context, removed, or added, with the number it holds on each side. */
export interface HunkLine {
  kind: 'ctx' | 'del' | 'add';
  text: string;
  /** Its number in the file as it was, or `null` for a line the change added. */
  old: number | null;
  /** And in the file as it is now, or `null` for a line the change removed. */
  new: number | null;
}

/** One hunk of a file a Bash command changed. */
export interface BashHunk {
  kind: 'hunk';
  header: string;
  lines: HunkLine[];
}

/** One file a Bash command changed. */
export interface BashFileDiff {
  path: string;
  created: boolean;
  deleted: boolean;
  hunks: BashHunk[];
}

/** One piece the patch grid draws: a two-sided fallback or a hunk. */
export type DiffPiece = { kind: 'diff'; old: string; new: string } | BashHunk;

/** A Bash call's edit diff, validated off the call's record. */
export interface BashEditDiff {
  files: BashFileDiff[];
  moreFiles: number;
  changedFiles: string[];
  skipped: boolean;
  unavailable: boolean;
  /** Added and removed lines across the listed files' valid hunks only. */
  added: number;
  removed: number;
}

/**
 * The lines of one hunk, each read by the character the wire prefixes it with
 * and numbered on both sides.
 *
 * **The numbers are counted from the hunk's own ranges**, which is what makes
 * two hunks in one file readable: without them each block is a change with no
 * way to see how far it sits from the one above it, and the header's range is
 * the only thing saying where either is. A removed line holds its number in
 * the file as it was and none in the file as it is; an added line the other way
 * round; a context line holds both, which is what holds the two sides in step.
 */
export function hunkLines(raw: unknown, oldStart: number, newStart: number): HunkLine[] {
  if (!Array.isArray(raw)) return [];
  const out: HunkLine[] = [];
  let old = oldStart;
  let next = newStart;
  for (const line of raw) {
    if (typeof line !== 'string' || line === '') continue;
    // By index, not by spreading the line: the spread costs one string per character.
    const mark = line.charAt(0);
    const kind = mark === '-' ? 'del' : mark === '+' ? 'add' : 'ctx';
    // **Only the three line kinds carry a column to skip.** Anything else is
    // the wire's own meta text - `\ No newline at end of file` is the one the
    // captures carry, 46 of them across 30 hunks - and keeps every character:
    // peeling any other line's first column would strip a leading tab. The
    // diff in the view this client replaced drew the same distinction, and the
    // counters below advance only for a real line, so the text after a marker
    // keeps its numbers too.
    const marked = mark === ' ' || mark === '+' || mark === '-';
    out.push({
      kind,
      text: marked ? line.slice(1) : line,
      old: kind === 'add' ? null : old,
      new: kind === 'del' ? null : next,
    });
    if (marked) {
      if (kind !== 'add') old += 1;
      if (kind !== 'del') next += 1;
    }
  }
  return out;
}

/** Where a hunk sits: `@@ -30,7 +30,9 @@`, the same shape every diff prints. */
export function headerOf(hunk: {
  oldStart?: unknown;
  oldLines?: unknown;
  newStart?: unknown;
  newLines?: unknown;
}): string {
  const num = (value: unknown): string => (typeof value === 'number' ? String(value) : '?');
  return `@@ -${num(hunk.oldStart)},${num(hunk.oldLines)} +${num(hunk.newStart)},${num(hunk.newLines)} @@`;
}

/** Whether `value` is an array, narrowed to unknown entries so reading it stays typed. */
function isArray(value: unknown): value is readonly unknown[] {
  return Array.isArray(value);
}

/** Whether `value` is a JSON object: non-null and not an array. */
function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === 'object' && value !== null && !isArray(value);
}

/** Whether `value` is a finite number, as a hunk's four range fields must be. */
function isFiniteNumber(value: unknown): value is number {
  return typeof value === 'number' && Number.isFinite(value);
}

/** The strings of a wire array, or `null` when the value is not an array or holds a non-string. */
function stringsOf(raw: unknown): string[] | null {
  if (!isArray(raw)) return null;
  const out: string[] = [];
  for (const entry of raw) {
    if (typeof entry !== 'string') return null;
    out.push(entry);
  }
  return out;
}

/** One hunk of a file, or `null` when its range or its lines are malformed. */
function hunkOf(entry: unknown): BashHunk | null {
  if (!isRecord(entry)) return null;
  const oldStart = entry.oldStart;
  const oldLines = entry.oldLines;
  const newStart = entry.newStart;
  const newLines = entry.newLines;
  if (
    !isFiniteNumber(oldStart) ||
    !isFiniteNumber(oldLines) ||
    !isFiniteNumber(newStart) ||
    !isFiniteNumber(newLines)
  ) {
    return null;
  }
  const lines = stringsOf(entry.lines);
  if (lines === null) return null;
  return {
    kind: 'hunk',
    header: headerOf({ oldStart, oldLines, newStart, newLines }),
    lines: hunkLines(lines, oldStart, newStart),
  };
}

/** One listed file, or `null` when its path is missing, empty or not a string. */
function fileOf(entry: unknown): BashFileDiff | null {
  if (!isRecord(entry)) return null;
  const path = entry.filePath;
  if (typeof path !== 'string' || path === '') return null;
  const hunks: BashHunk[] = [];
  if (isArray(entry.hunks)) {
    for (const raw of entry.hunks) {
      const hunk = hunkOf(raw);
      if (hunk !== null) hunks.push(hunk);
    }
  }
  return {
    path,
    created: entry.created === true,
    deleted: entry.deleted === true,
    hunks,
  };
}

/**
 * The diff a Bash call's record carries, or `null` when it carries none.
 *
 * **A malformed entry costs its own file or hunk, never the record**: the
 * engine's list is data from outside, and one bad range must not hide the
 * files around it. The record still answers `null` unless there is something
 * to draw: a listed file, or one of the edge flags. `changedFiles` alone is
 * not one - it only names paths beside an unavailable diff - so it never
 * turns an otherwise empty record into a row.
 *
 * Totals count only the add and del lines of the listed files' valid hunks;
 * `moreFiles` names unlisted files and never enters those figures.
 */
export function bashEditDiffOf(record: unknown): BashEditDiff | null {
  if (!isRecord(record)) return null;
  const raw = record.bashEditDiff;
  if (!isRecord(raw)) return null;
  const files: BashFileDiff[] = [];
  if (isArray(raw.files)) {
    for (const entry of raw.files) {
      const file = fileOf(entry);
      if (file !== null) files.push(file);
    }
  }
  const more = raw.moreFiles;
  const moreFiles = isFiniteNumber(more) && Number.isInteger(more) && more >= 0 ? more : 0;
  const changedFiles = isArray(raw.changedFiles)
    ? raw.changedFiles.filter((entry): entry is string => typeof entry === 'string' && entry !== '')
    : [];
  const skipped = raw.skipped === true;
  const unavailable = raw.unavailable === true;
  if (files.length === 0 && !skipped && !unavailable && moreFiles === 0) return null;
  let added = 0;
  let removed = 0;
  for (const file of files) {
    for (const hunk of file.hunks) {
      for (const line of hunk.lines) {
        if (line.kind === 'add') added += 1;
        else if (line.kind === 'del') removed += 1;
      }
    }
  }
  return { files, moreFiles, changedFiles, skipped, unavailable, added, removed };
}

/**
 * The row's summary figure: the listed file count and the displayed totals,
 * shown open or collapsed and repeated in the open caption, or `null` when
 * the row has no drawable patch to figure (no listed files, or a skipped
 * diff). The engine emits `unavailable` beside the files it could parse when
 * one other changed file could not be diffed, so an unavailable diff that
 * still lists files draws its figure.
 */
export function bashDiffFigure(diff: BashEditDiff | null): string | null {
  if (diff === null || diff.files.length === 0 || diff.skipped) return null;
  const count = diff.files.length;
  return `${count} ${count === 1 ? 'file' : 'files'} \u{b7} +${diff.added} \u{2212}${diff.removed}`;
}

/**
 * The byte probe the format is read from.
 *
 * **The NEW side only, and only when it can be known.** A `diff` piece is
 * the fallback an Edit or MultiEdit builds from its own two sides when the
 * result carries no hunk (a Write's fallback is a hunk from line zero), so
 * its new side is the replacement the panel draws: a shebang replacement
 * names the new grammar, and an emptied new side names nothing. A hunk
 * carries only its own slice; its first lines are the file's only when the
 * slice starts at line 1, and a shebang cannot be guessed from a slice
 * that begins later - that answers `null`, which leaves the path's own
 * extension and filename table to decide.
 */
function probeOf(pieces: DiffPiece[]): Uint8Array | null {
  const piece = pieces[0];
  if (piece === undefined) return null;
  if (piece.kind === 'diff') {
    return piece.new === '' ? null : new TextEncoder().encode(piece.new);
  }
  const first = piece.lines[0];
  if (first === undefined || (first.old !== 1 && first.new !== 1)) return null;
  const newSide = piece.lines
    .filter((line) => line.kind !== 'del')
    .map((line) => line.text)
    .join('\n');
  return new TextEncoder().encode(newSide);
}

/**
 * The grammar a patch draws in, or `null` when the path names none.
 *
 * Shared by the patch grid and the code panel's language strip so the
 * tokenising grammar and the strip cannot drift.
 */
export function diffLanguage(pieces: DiffPiece[], path: string): string | null {
  const format = formatOf(path, probeOf(pieces));
  return format.kind === 'code' ? format.language : null;
}
