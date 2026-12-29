/**
 * The text a conversation carries, as a page draws it.
 *
 * **Stripping escape sequences is the client's, not the server's.** A
 * terminal's escapes are a rendering of text that has none, so the server
 * sends what the command produced and the page takes the escapes off. It is
 * not a cosmetic step: a browser has no terminal to obey a CSI, so what it
 * draws is the RESIDUE - and an unterminated sequence eats the text after it,
 * which leaves the reader a truncated command rather than a styled one.
 *
 * The sequences are scanned rather than matched, because the interesting case
 * is the one that never terminates: a pattern that requires a terminator
 * leaves most of a truncated sequence on the page, which is the failure this
 * exists to prevent. A scan also reads as what it is, where a regular
 * expression over control characters reads as punctuation.
 */

import { isToolSearch, queryHeadline, queryOf } from './toolsearch';

/** What a terminal acts on rather than prints. */
export const ESCAPE = 27;
const BELL = 7;
export const TAB = 9;
export const LINE_FEED = 10;
export const DELETE = 127;

/**
 * Where the sequence starting at `at` (the escape itself) ends, and the SGR
 * parameter string when it is one.
 *
 * `at` is the escape itself. Every branch answers past the sequence's last
 * character. An unterminated OSC answers the end of the text, and an
 * unterminated CSI answers the first byte that cannot be part of one - which
 * is friendlier than a terminal, and leaves the text after a truncated
 * sequence rather than eating it.
 *
 * `sgr` is the raw parameter text of an SGR sequence (`ESC [ ... m`), `''`
 * when it carries none, and `null` for every other sequence. The caller
 * interprets the parameters; this module only finds the bytes.
 */
export function sequenceAt(text: string, at: number): { end: number; sgr: string | null } {
  const next = text.charCodeAt(at + 1);
  if (Number.isNaN(next)) return { end: text.length, sgr: null };

  // A STRING CONTROL carries a payload: OSC `]` (a window title, a hyperlink, a
  // notification), DCS `P`, SOS `X`, PM `^` and APC `_`. Five introducers, and
  // the payload is never text.
  //
  // The four beyond OSC are what a device answers with - a terminal capability
  // query, a graphics payload - and reading them as the escape and one
  // character puts `q~xyz` on the page where a terminal drew nothing.
  //
  // **Only OSC ends at a bell.** The other four end at a string terminator
  // alone (ECMA-48, and xterm agrees), so a bell inside one is payload and
  // cutting there prints its tail as text. The reverse is that one carrying a
  // bell and no terminator eats the text after it - what an unterminated OSC
  // already does, and the safe direction.
  if (next === 0x5d || next === 0x50 || next === 0x58 || next === 0x5e || next === 0x5f) {
    const endsAtBell = next === 0x5d;
    for (let scan = at + 2; scan < text.length; scan += 1) {
      const code = text.charCodeAt(scan);
      if (endsAtBell && code === BELL) return { end: scan + 1, sgr: null };
      if (code === ESCAPE && text.charCodeAt(scan + 1) === 0x5c)
        return { end: scan + 2, sgr: null };
    }
    return { end: text.length, sgr: null };
  }

  // CSI ends at a byte in `@` to `~` once the parameter and intermediate
  // bytes are behind it.
  if (next === 0x5b) {
    let scan = at + 2;
    while (scan < text.length) {
      const code = text.charCodeAt(scan);
      const final = code >= 0x40 && code <= 0x7e;
      const parameter = code >= 0x30 && code <= 0x3f;
      const intermediate = code >= 0x20 && code <= 0x2f;
      if (final) return { end: scan + 1, sgr: code === 0x6d ? text.slice(at + 2, scan) : null };
      if (!parameter && !intermediate) return { end: scan, sgr: null };
      scan += 1;
    }
    return { end: text.length, sgr: null };
  }

  // An escape with an INTERMEDIATE byte is three long, and this is the family
  // a reset is written with: `sgr0` on this machine's terminfo is `\E(B\E[m`,
  // so reading `ESC ( B` as two bytes leaves a bare `B` on the page where a
  // terminal drew nothing.
  if (next >= 0x20 && next <= 0x2f) {
    const last = text.charCodeAt(at + 2);
    return { end: Number.isNaN(last) ? text.length : at + 3, sgr: null };
  }

  // Every other escape is the escape and one character.
  return { end: at + 2, sgr: null };
}

/**
 * A Slack id is not a name to print.
 *
 * The server's own heuristic, ported as it stands: an uppercase initial and
 * nothing but uppercase or digits after it, with no length floor and no
 * letter restriction. It is a heuristic and the server says so - an all-caps
 * channel name matches it and loses its `#` - but a client that tightened it
 * for looks would drop the author clause on a `B…` bot id where the view this
 * client replaced dropped it, which is one more rule that is not the rule it
 * ports.
 *
 * Shared by the two places that must not dress an id as a name: the author
 * clause of a Slack envelope, and a channel marker.
 */
export function isSlackId(value: string): boolean {
  const [first, ...rest] = value;
  if (first === undefined || !/^[A-Z]$/.test(first)) return false;
  return rest.every((letter) => /^[A-Z0-9]$/.test(letter));
}

/**
 * `text` with the sequences a terminal would have obeyed taken out.
 *
 * Tab and newline survive, because they are layout the writer meant.
 * Carriage return does not: it is an instruction to overwrite a line the page
 * is not drawing line by line, so obeying it would need a terminal and
 * printing it would leave a control character in the text.
 */
export function stripEscapes(text: string): string {
  let out = '';
  let at = 0;
  while (at < text.length) {
    const code = text.charCodeAt(at);
    if (code === ESCAPE) {
      at = sequenceAt(text, at).end;
      continue;
    }
    // Anything below a space is a control the terminal acts on, save the two
    // that are layout.
    if (code < 0x20 ? code === TAB || code === LINE_FEED : code !== DELETE) out += text[at];
    at += 1;
  }
  return out;
}

/** The gutter the CLI writes on a Read's result: the line's number, then a tab. */
const READ_GUTTER = /^\s*\d+\t/;

/**
 * A Read result's text with the CLI's line-number gutter taken off.
 *
 * **The gutter is not the file.** `Read` answers every line as `N<TAB>text`,
 * so a markdown file's `#` sits after a number and renders as a paragraph
 * rather than a heading. Stripped only when the body is at least two lines
 * and EVERY non-empty line carries the gutter: a one-line file that happens
 * to read `1<TAB>hello` is the file, and must not lose its words.
 */
export function withoutLineNumbers(text: string): string {
  const lines = text.split('\n');
  const numbered = lines.filter((line) => line !== '');
  if (numbered.length < 2) return text;
  if (!numbered.every((line) => READ_GUTTER.test(line))) return text;
  return lines.map((line) => line.replace(READ_GUTTER, '')).join('\n');
}

/**
 * The first line of a body that says anything.
 *
 * A card's row is one line by the design's own rule and a message can be any
 * length, so what goes on the row is its first real line. The full text stays
 * where it belongs, in the body the row opens on.
 */
export function firstLine(text: string): string {
  return (
    text
      .split('\n')
      .find((line) => line.trim() !== '')
      ?.trim() ?? ''
  );
}

/** A table's rules row: a line of nothing but its own marks. */
function rulesRow(line: string): boolean {
  return line.includes('-') && /^\|?[ \t:|-]+\|?$/.test(line);
}

/** A thematic break or a setext underline: a line of one repeated mark. */
function underline(line: string): boolean {
  return /^(?:-{3,}|\*{3,}|_{3,}|={3,})$/.test(line.replace(/[ \t]/g, ''));
}

/** A line's quote prefix, every level of it, taken off. */
function unquoted(line: string): string {
  return line.replace(/^(?:>\s?)+/, '');
}

/** A line that starts a block of its own, which a table's rows can never be. */
function blockStart(line: string): boolean {
  return (
    line === '' ||
    /^#{1,6}(?:\s|$)/.test(line) ||
    /^(?:[-*+]|\d+[.)])\s+/.test(line) ||
    /^`{3,}/.test(line) ||
    /^~{3,}/.test(line) ||
    underline(line)
  );
}

/** One table row as its cells, splitting only unescaped pipes. */
function cellsOf(row: string): string[] {
  return row
    .replace(/^\|/, '')
    .replace(/\|$/, '')
    .split(/(?<!\\)\|/)
    .map((cell) => cell.trim().replace(/\\\|/g, '|'));
}

/** One table row as its cells, joined as words; the outer pipes are optional. */
function tableWords(row: string): string {
  return cellsOf(row).map(stripLinks).join(' \u{b7} ');
}

/**
 * Whether two lines open a table: a header with pipes over the rules row, and
 * the same number of cells in both.
 *
 * **The cell count is the guard.** A setext heading is its title over a run of
 * `-`, and a title containing a pipe otherwise read as a table header over its
 * separator; a real table's delimiter row has one cell per column.
 */
function tableStart(head: string, next: string): boolean {
  return head.includes('|') && rulesRow(next) && cellsOf(head).length === cellsOf(next).length;
}

/**
 * A line's links as their words: an inline link, a reference link, an
 * autolink of any scheme, and a bare email address.
 *
 * A preview is a pointer: an anchor rendered inside it is a focus stop nested
 * in a summary and takes the browser's default blue (#3206).
 */
function stripLinks(text: string): string {
  return text
    .replace(/!?\[([^\]]*)\]\([^)]*\)/g, '$1')
    .replace(/\[([^\]]*)\]\[[^\]]*\]/g, '$1')
    .replace(
      /<((?:[A-Za-z][A-Za-z0-9+.-]{1,31}:[^<>\s]*)|(?:[^\s<>@]+@[^\s<>]+\.[^\s<>]+))>/g,
      '$1',
    );
}

/** The marker characters a line's own marks are made of, taken off. */
function markOff(line: string): string {
  // **A task box is a list item's box, not any bracket.** `[x](url)` is a
  // link and `[x] prose` is prose; only a box that follows a list marker is
  // the task list's.
  const task = /^(?:[-*+]|\d+[.)])\s+\[[ xX]\](?:\s+|$)/.exec(line);
  const text =
    task !== null ? line.slice(task[0].length) : line.replace(/^(?:[-*+]|\d+[.)])\s+/, '');
  return stripLinks(text.replace(/^#{1,6}(?:\s+|$)/, ''));
}

/** A run of code text, wrapped so the inline renderer draws it literally. */
function codeSpan(text: string): string {
  const runs = [...text.matchAll(/`+/g)].map((hit) => (hit[0] ?? '').length);
  const ticks = '`'.repeat(Math.max(0, ...runs) + 1);
  // **A backtick at either edge merges with the delimiter.** The closing run
  // then parses as longer than the opener, the span fails, and the raw
  // backticks draw as themselves; CommonMark's pad keeps the two apart, and
  // the renderer takes one space back off each edge.
  const pad = text.startsWith('`') || text.endsWith('`') ? ' ' : '';
  return `${ticks}${pad}${text}${pad}${ticks}`;
}

/**
 * A body as one line, ready for inline markdown: block marks off, lines joined,
 * space collapsed.
 *
 * **For a thought, the first line is often a stub** - "Let me orient. State:" -
 * with the substance a line or two below, so a row previewing `firstLine` says
 * nothing. The row takes this joined text as its opening - a preview caps it
 * and marks the rest with an ellipsis (`previewText`), and the whole thought
 * stays behind the fold. Block marks go because one line cannot draw a
 * heading, a list or a fence: they would land as raw `##` and `- ` where the
 * words should be.
 *
 * **A table is a block, and its marks go too.** The rules row and every cell's
 * pipes were most of what a report preview was made of (#3206), so a table
 * block's rows join as words - with or without the outer pipes GFM allows, and
 * under a quote's markers as well. A line is read as a table only where its
 * next line is a rules row of the same cell count, so prose that happens to
 * hold a pipe keeps it.
 *
 * **A link stays its words**, whatever wrote it: an inline link, a reference
 * link, an autolink of any scheme, an email address.
 *
 * **Code stays literal.** A fence (backticks or tildes, closing only on a run
 * at least as long as its opener) and an indented block are wrapped in a code
 * span, so their marks are drawn rather than read; code indentation collapses,
 * because a preview is one line.
 */
export function joinedLine(text: string): string {
  const lines = text.split('\n');
  const out: string[] = [];
  /** The fence being read: its character, run length and content so far. */
  let fence: { ch: string; len: number; body: string[] } | null = null;
  for (let at = 0; at < lines.length; at += 1) {
    const raw = lines[at] ?? '';
    const line = raw.trim();
    if (fence !== null) {
      const closes = /^(`{3,}|~{3,})\s*$/.exec(line);
      const run = closes?.[1] ?? '';
      if (run.startsWith(fence.ch) && run.length >= fence.len) {
        if (fence.body.length > 0) out.push(codeSpan(fence.body.join(' ')));
        fence = null;
        continue;
      }
      fence.body.push(line);
      continue;
    }
    const opens = /^(`{3,}|~{3,})/.exec(line);
    if (opens !== null) {
      const run = opens[1] ?? '';
      fence = { ch: run[0] ?? '`', len: run.length, body: [] };
      continue;
    }
    // An indented block is code, and its marks are words as written.
    if (/^(?: {4}|\t)/.test(raw) && line !== '') {
      out.push(codeSpan(line));
      continue;
    }
    if (line === '') continue;
    const bare = unquoted(line);
    // A reference definition is plumbing, not words.
    if (/^\[[^\]]+\]:\s+\S+/.test(bare)) continue;
    // A table block starts at a header line and the rules row right below it.
    const next = unquoted((lines[at + 1] ?? '').trim());
    if (tableStart(bare, next)) {
      out.push(tableWords(bare));
      at += 2;
      while (at < lines.length) {
        const row = unquoted((lines[at] ?? '').trim());
        // **A block of its own ends the table**, even when it holds a pipe: a
        // heading or a list right after a table is not a row of it.
        if (row === '' || !row.includes('|') || blockStart(row)) break;
        out.push(tableWords(row));
        at += 1;
      }
      // The while left `at` on the first line that is not a row; the loop's
      // own increment is what moves past it.
      at -= 1;
      continue;
    }
    // An orphan rules row, a thematic break, a setext underline.
    if (underline(bare)) continue;
    out.push(markOff(bare));
  }
  // **A fence that never closes still holds its words.** A message arriving a
  // piece at a time ends inside its own fence; dropping the body there lost
  // everything after the opener.
  if (fence !== null && fence.body.length > 0) out.push(codeSpan(fence.body.join(' ')));
  return out.join(' ').replace(/\s+/g, ' ').trim();
}

/** Whether a code unit is a high or low surrogate half. */
function isHigh(unit: number): boolean {
  return unit >= 0xd800 && unit <= 0xdbff;
}

function isLow(unit: number): boolean {
  return unit >= 0xdc00 && unit <= 0xdfff;
}

const PUNCT = /[\p{P}\p{S}]/u;

function isSpace(ch: string | undefined): boolean {
  return ch === undefined || /\s/.test(ch);
}

function isPunct(ch: string | undefined): boolean {
  return ch !== undefined && PUNCT.test(ch);
}

/**
 * `max`, stepped back off a surrogate pair a cut through it would split.
 *
 * **Every preview cut goes through this**, the fallback's plain one included:
 * a cap landing inside an astral character otherwise ends the slice on a lone
 * high half, which draws as U+FFFD.
 */
function stepOffSurrogate(text: string, max: number): number {
  return isHigh(text.charCodeAt(max - 1)) && isLow(text.charCodeAt(max)) ? max - 1 : max;
}

/** A paired mark: the opener at `open`, the closer at `close`, both `len` long. */
interface MarkSpan {
  open: number;
  close: number;
  len: number;
  /** Whether the pair is a code span, whose content is literal text. */
  code: boolean;
}

/** One run of emphasis-like characters, as the pairing walk reads it. */
interface Delimiter {
  /** Where the run's unconsumed characters start. */
  pos: number;
  /** How many are still unconsumed. */
  len: number;
  /** How many of the run's characters a closer has already eaten from its start. */
  head: number;
  /** The run's whole length, before any pairing - what rule 9/10 reads. */
  orig: number;
  /** Where the run sits in arrival order, so a match can drop what it enclosed. */
  seq: number;
  ch: '*' | '_' | '~';
  open: boolean;
  close: boolean;
}

/**
 * CommonMark's rule of three (spec rules 9 and 10).
 *
 * **A pair is refused where either run can both open and close, the two
 * runs' lengths sum to a multiple of 3, and neither length is itself a
 * multiple of 3.** `a*a**` is the worked case: the renderer draws no
 * emphasis at all, where a matcher reading only flanking pairs a star and
 * strips marks the page would have drawn.
 */
function ruleOfThreeBlocks(opener: Delimiter, closer: Delimiter): boolean {
  // **Emphasis runs only.** CommonMark's rules 9 and 10 govern `*` and `_`;
  // markdown-it's strikethrough has no such rule, so a `~~` pair it draws is
  // never refused here (and a cut through one must still find the span).
  if (opener.ch !== '*' && opener.ch !== '_') return false;
  const either = (opener.open && opener.close) || (closer.open && closer.close);
  if (!either) return false;
  return (opener.orig + closer.orig) % 3 === 0 && (opener.orig % 3 !== 0 || closer.orig % 3 !== 0);
}

/**
 * The paired code and emphasis spans of `text`, as far as pairing can tell.
 *
 * **A cut must never split a pair.** The preview's cap slices the joined body;
 * cutting inside `**bold**` or `` `code` `` leaves the opener on the page as
 * itself. The spans here are what the cut avoids - see `previewText` - and
 * what `withoutMarks` takes off for a plain-text tail.
 */
function pairedSpans(text: string): MarkSpan[] {
  const spans: MarkSpan[] = [];
  // Code spans: a backtick run pairs with the next run of the same length.
  const ticks: { at: number; len: number }[] = [];
  for (let at = 0; at < text.length; at += 1) {
    if (text[at] !== '`' || text[at - 1] === '\\') continue;
    let end = at + 1;
    while (text[end] === '`') end += 1;
    ticks.push({ at, len: end - at });
    at = end - 1;
  }
  const code: MarkSpan[] = [];
  for (let i = 0; i < ticks.length; i += 1) {
    const open = ticks[i];
    if (open === undefined) continue;
    for (let j = i + 1; j < ticks.length; j += 1) {
      const close = ticks[j];
      if (close === undefined || close.len !== open.len) continue;
      const span = { open: open.at, close: close.at, len: open.len, code: true };
      code.push(span);
      spans.push(span);
      i = j;
      break;
    }
  }
  const inCode = (pos: number): boolean => code.some((span) => span.open < pos && pos < span.close);
  // Emphasis and strikethrough runs, matched the way the renderer matches
  // them: in run order, each closer pairs with the nearest preceding opener of
  // its character, and every run between the two is consumed with the pair.
  // That is what keeps the span set NON-CROSSING, where pairing by character
  // and length alone left spans that crossed (`**a *b** c*`) and a cut through
  // them put half a mark on the row.
  //
  // **The flanking rules are markdown-it's**, read from the characters either
  // side of the run. A `*` may open or close wherever its flanking allows,
  // including between two words: `2*3*4*5` pairs its first two stars and
  // leaves the third literal (`2<em>3</em>4*5`), and `foo**bar**baz` is
  // strong. `_` never opens or closes intraword (`snake_case_name` keeps both
  // marks). A run may be any length: `***Verdict:***` is both.
  const runs: Delimiter[] = [];
  for (let at = 0; at < text.length; at += 1) {
    const ch = text[at];
    if (ch !== '*' && ch !== '_' && ch !== '~') continue;
    if (text[at - 1] === '\\' || inCode(at)) continue;
    let end = at + 1;
    while (text[end] === ch) end += 1;
    const prev = text[at - 1];
    const next = text[end];
    const left = !isSpace(next) && (!isPunct(next) || isSpace(prev) || isPunct(prev));
    const right = !isSpace(prev) && (!isPunct(prev) || isSpace(next) || isPunct(next));
    const open = ch === '_' ? left && (!right || isPunct(prev)) : left;
    const close = ch === '_' ? right && (!left || isPunct(next)) : right;
    runs.push({ pos: at, len: end - at, head: 0, orig: end - at, seq: -1, ch, open, close });
    at = end - 1;
  }
  // **One opener list per character, never one mixed list.** A closer can
  // only pair with its own character, so a closer of one character must not
  // walk the openers of another: with one shared list, a long run of `_`
  // openers ahead of every `*` closer made the fold quadratic (#3206 - a
  // 192k input took most of a second where the old matcher took 11ms).
  const openers: Record<Delimiter['ch'], Delimiter[]> = { '*': [], _: [], '~': [] };
  let nextSeq = 0;
  for (const run of runs) {
    // **A closer closes before it opens, and its remainder closes again
    // before it would open.** `***Verdict:***` takes two characters and then
    // one; a `**` whose nearest opener is a lone `*` settles for that star.
    // **A `~` pair is always two tilde characters**, never one: markdown-it's
    // strikethrough pairs runs of at least two (`~~~x~~~` keeps one tilde
    // each side), so a lone tilde is never a delimiter.
    while (run.close && run.len >= (run.ch === '~' ? 2 : 1)) {
      const stack = openers[run.ch];
      let found = -1;
      for (let at = stack.length - 1; at >= 0; at -= 1) {
        const held = stack[at];
        if (held === undefined || held.len < (run.ch === '~' ? 2 : 1)) continue;
        // A refused opener is not a match: the search carries on to the one
        // before it, and the skipped delimiter stays live for another closer.
        if (ruleOfThreeBlocks(held, run)) continue;
        found = at;
        break;
      }
      if (found < 0) break;
      const opener = stack[found];
      if (opener === undefined) break;
      const take = opener.ch === '~' ? 2 : opener.len >= 2 && run.len >= 2 ? 2 : 1;
      // The opener is eaten from its end and the closer from its start, which
      // is how `***x***` nests an em around a strong rather than crossing.
      spans.push({
        open: opener.pos + opener.len - take,
        close: run.pos + run.head,
        len: take,
        code: false,
      });
      opener.len -= take;
      run.head += take;
      run.len -= take;
      // **Everything the pair enclosed is consumed with it**: a delimiter
      // between an opener and the closer that matched it, of any character,
      // can never pair across them. Arrival order is what says which those
      // are, so every list drops the runs that came after the opener.
      for (const list of Object.values(openers)) {
        while (list.length > 0 && (list[list.length - 1]?.seq ?? -1) > opener.seq) list.pop();
      }
    }
    if (run.len >= (run.ch === '~' ? 2 : 1) && run.open) {
      openers[run.ch].push({ ...run, pos: run.pos + run.head, head: 0, seq: nextSeq });
      nextSeq += 1;
    }
  }
  return spans;
}

/**
 * `text` as a row's one-line preview: its first `max` units, cut where no mark
 * is left half-open, with an ellipsis.
 *
 * **The cap is not a slice.** A plain slice puts the whole body in the row's
 * DOM text and accessible name (#3206), and a slice inside a paired mark
 * splits it. The cut therefore stops before any paired span it would cross,
 * and steps back off a surrogate pair so a code point is never halved. A
 * literal mark - an intraword `_`, an unmatched `_` in prose - is not a span
 * and is never touched; a single intraword `*` is a span where the renderer
 * pairs it, so the cut treats it as one.
 */
export function previewText(text: string, max: number): string {
  if (text.length <= max) return text;
  const cut = cutAt(text, max);
  // **A mark that opens at the start swallows the whole cap.** A fence or a
  // code span holding the first `max` units gives a cut of 0, and an empty
  // preview says nothing; the plain words are the fallback.
  const head = text.slice(0, cut).trim();
  if (head === '' || !/[\p{L}\p{N}]/u.test(head)) {
    // **The fallback is the bare words, and a code slice stays code.**
    // `withoutMarks` takes the paired marks off - including the backticks -
    // but the marks that lived INSIDE a code span were never pairs: sliced
    // plainly they can pair across the cut or render as live markdown, which
    // is not what the code wrote. Where the cap fell inside a code span the
    // slice is wrapped back into one, so every mark in it stays literal; any
    // other bare slice takes the span-aware cut, because the marks it still
    // carries can pair there.
    const bare = withoutMarks(text);
    const fromCode = pairedSpans(text).some(
      (span) => span.code && span.open < max && max <= span.close + span.len,
    );
    if (bare.length <= max) return fromCode ? codeSpan(bare) : bare;
    const plain = fromCode ? stepOffSurrogate(bare, max) : cutAt(bare, max);
    const slice = bare.slice(0, plain).trimEnd();
    if (slice === '') return '\u{2026}';
    return `${fromCode ? codeSpan(slice) : slice}\u{2026}`;
  }
  return `${text.slice(0, cut)}\u{2026}`;
}

/**
 * Where a preview of `text` cuts: stepped back off a surrogate half, then moved
 * out of any paired span it would split.
 *
 * A cut inside a pair's closer keeps the pair whole; one before the closer
 * takes the opener out with it. Either way no half mark reaches the page.
 * **The pass repeats**: moving the cut back for one span can land it inside
 * another (an outer pair around an inner one), so a single pass could leave
 * the cut splitting the span the previous move landed in.
 */
function cutAt(text: string, max: number): number {
  let cut = stepOffSurrogate(text, max);
  const spans = pairedSpans(text);
  let moved = true;
  while (moved) {
    moved = false;
    for (const span of spans) {
      if (span.open >= cut) continue;
      const end = span.close + span.len;
      if (cut >= end) continue;
      cut = cut > span.close ? end : span.open;
      moved = true;
    }
  }
  while (cut > 0 && /\s/.test(text[cut - 1] ?? '')) cut -= 1;
  return cut;
}

/**
 * `text` with its paired inline marks taken off, for a surface that draws plain
 * text: the emphasis and code markers go, the words they wrapped stay.
 *
 * **Literal marks stay literal.** `file_path`'s intraword underscore and a
 * `*` between digits are not pairs, so nothing is deleted from them.
 */
export function withoutMarks(text: string): string {
  const spans = pairedSpans(text);
  if (spans.length === 0) return text;
  const units = text.split('');
  for (const span of spans) {
    for (let at = span.open; at < span.open + span.len; at += 1) units[at] = '';
    for (let at = span.close; at < span.close + span.len; at += 1) units[at] = '';
    // **A code span's edge space comes off with its delimiter.** CommonMark
    // strips one leading and one trailing space when both are there and the
    // content is not all spaces - which is what makes `codeSpan`'s pad, added
    // so an edge backtick cannot merge with the delimiter, come back off on a
    // plain surface instead of drawing as a double space. **The guard is
    // markdown-it's**: a line break normalises to a space before its edge
    // test, and `/[^ ]/` decides "all spaces", so a tab or any other
    // character counts as content while a span of two spaces keeps both.
    if (span.code) {
      const from = span.open + span.len;
      const to = span.close;
      const content = text.slice(from, to).replace(/\r\n?/g, '\n').replace(/\n/g, ' ');
      if (content.startsWith(' ') && content.endsWith(' ') && /[^ ]/.test(content)) {
        // **A raw CRLF edge is one normalised space in two units.** Clear the
        // whole pair, or half a line ending survives where the renderer
        // stripped the space it became.
        const leading = text[from] === '\r' && text[from + 1] === '\n' ? 2 : 1;
        const trailing = text[to - 1] === '\n' && text[to - 2] === '\r' ? 2 : 1;
        for (let at = from; at < from + leading; at += 1) units[at] = '';
        for (let at = to - trailing; at < to; at += 1) units[at] = '';
      }
    }
  }
  return units.join('');
}

/**
 * What names a call on its own row.
 *
 * Read from the call's own input, in the order the kind of call makes sense:
 * a read names its file, a command names what it was for, a search names what
 * it looked for, a fetch names where, a skill names which skill it invoked.
 * Anything else keeps the tool's own name, which is honest about a row this
 * page has no better word for.
 *
 * The order matters because a call carries several of these keys: an edit has
 * both a path and a diff, and a command has both its own words and the
 * description it was given. Taking the first key present rather than the first
 * one that applies is how a command ends up named by its own text when the
 * description was the thing a reader needed.
 */
export function headline(name: string, input: unknown): string {
  const fields = (input ?? {}) as Record<string, unknown>;
  const text = (key: string): string | null => {
    const value = fields[key];
    return typeof value === 'string' && value.trim() !== '' ? value : null;
  };

  if (name === 'Bash' || name === 'BashOutput') {
    return text('description') ?? text('command') ?? name;
  }
  if (name === 'Skill') {
    // The skill's own name, which is the argument the call carries and the
    // thing the family label cannot say: `skill` names the class, and the
    // tool's own name is `Skill`, so the row would otherwise repeat itself.
    // `advisor` is not here: it carries `query`, and the chain below already
    // names it.
    const skill = text('skill');
    if (skill === null) return name;
    const args = text('args');
    return args === null ? skill : `${skill} ${args}`;
  }
  if (name === 'LSP') {
    // **The row names the operation and its subject, never `LSP` twice.**
    // The glyph is already the family's, so the bare tool name was the one
    // thing on the row that said nothing about the call. A symbol search's
    // subject is the query, not the file the cursor sat in: two searches in
    // one file must not draw as one row.
    const operation = text('operation');
    const query = text('query');
    if (query !== null) return operation === null ? query : `${operation} \u{b7} ${query}`;
    const file = text('filePath');
    if (file === null) return operation ?? name;
    const line = typeof fields['line'] === 'number' ? `:${fields['line']}` : '';
    return operation === null ? `${file}${line}` : `${operation} \u{b7} ${file}${line}`;
  }
  if (isToolSearch(name)) return queryHeadline(queryOf(input));
  return (
    text('file_path') ??
    // Before `path`, because the calls that carry both - a search's pattern
    // and the tree it searched - are named by what they looked FOR.
    text('pattern') ??
    text('path') ??
    text('query') ??
    text('url') ??
    text('command') ??
    text('description') ??
    name
  );
}

/** One hit of a search call: where it is, and the line the match sits in. */
interface SearchHit {
  path: string;
  line: string;
  /** The line's own text, which the row draws under its location. */
  src: string;
}

/**
 * `path:line:content` as three parts, or `null` for a line that is not that
 * shape.
 */
function splitHit(line: string): SearchHit | null {
  const first = line.indexOf(':');
  if (first <= 0) return null;
  const path = line.slice(0, first);
  if (path.includes(' ')) return null;
  const rest = line.slice(first + 1);
  const second = rest.indexOf(':');
  const number = second === -1 ? rest : rest.slice(0, second);
  if (number === '' || !/^\d+$/.test(number)) return null;
  const src = second === -1 ? '' : rest.slice(second + 1).trimStart();
  return { path, line: number, src };
}

/**
 * What a search call came back with, one hit per row, or `null` when the text
 * is not a set of hits.
 *
 * The wire's shape is `path:line:content`, and every line has to be one: a
 * single line that is not is the whole body reading as something else - a
 * command's output, a file's contents - and drawing it as hits would put half
 * a log behind line numbers.
 *
 * **The location and the line are two elems, not one string with a newline in
 * it.** The design drew them as a single run with a line break character,
 * which works only where a rule has already made the box pre-formatted: here
 * nothing does, so the newline collapses and every hit draws as one line with
 * its own location and text run together.
 */
export function searchHits(text: string): SearchHit[] | null {
  const lines = text.split('\n').filter((line) => line.trim() !== '');
  if (lines.length === 0) return null;
  const hits: SearchHit[] = [];
  for (const line of lines) {
    const hit = splitHit(line);
    if (hit === null) return null;
    hits.push({ ...hit, src: stripEscapes(hit.src) });
  }
  return hits;
}

/**
 * A tool's own name, with the wire's prefix taken off.
 *
 * An MCP tool is named `mcp__<server>__<tool>` on the wire, and the server is
 * not this function's to drop: the row's title wears it in front of this
 * (`titleOf`) for every server other than `forge`, whose own tools are bare
 * names now and whose legacy `mcp__forge__` spelling never wears a server
 * prefix on the title - except a browser call, which titles as `browser`
 * whatever server carried it. What comes off here is the plumbing between the
 * two, never the name a reader needs.
 */
export function toolName(name: string): string {
  if (!name.startsWith('mcp__')) return name;
  const afterServer = name.slice('mcp__'.length);
  // Everything after the SECOND separator, not a split on both: a tool's own
  // name can carry a separator of its own, and `agents__list` is one word.
  const cut = afterServer.indexOf('__');
  const rest = cut === -1 ? afterServer : afterServer.slice(cut + 2);
  return rest === '' ? name : rest;
}
