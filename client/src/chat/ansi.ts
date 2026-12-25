/**
 * A command's own colour, read off the escapes it wrote and drawn in the
 * page's theme.
 *
 * **A terminal's escapes are a rendering of text, and this is the page's
 * rendering of them.** The server hands the command's bytes over as written;
 * the box that draws them reads the SGR parameters (colour, bold, dim,
 * italic, underline) into runs the sheet styles, and drops every sequence it
 * cannot draw rather than printing it - a browser has no terminal to obey a
 * cursor move, so printing one would put its residue on the page.
 *
 * **The colours are the theme's, not the command's codes**: each of the
 * sixteen maps to a token the sheet already owns, so a coloured row belongs to
 * the same palette as the rest of the page. Extended colour (`38;5;n`,
 * `38;2;r;g;b`) is read as the sequence it is and leaves the current colour
 * alone - nothing is invented for it, and nothing leaks.
 */

import { DELETE, ESCAPE, LINE_FEED, sequenceAt, TAB } from './text';

/** One run of text that draws in one style. */
export interface AnsiRun {
  text: string;
  /** The sheet's classes for the run, space-separated; empty for the box's own tone. */
  cls: string;
}

/**
 * The colour each foreground parameter names, by the parameter itself.
 *
 * A map rather than a range check plus an index, because the index reads back
 * `string | undefined` and the guard that would follow can never fire - the
 * range already said the entry is there.
 */
const FOREGROUND = new Map<number, { name: string; bright: boolean }>([
  [30, { name: 'black', bright: false }],
  [31, { name: 'red', bright: false }],
  [32, { name: 'green', bright: false }],
  [33, { name: 'yellow', bright: false }],
  [34, { name: 'blue', bright: false }],
  [35, { name: 'magenta', bright: false }],
  [36, { name: 'cyan', bright: false }],
  [37, { name: 'white', bright: false }],
  [90, { name: 'black', bright: true }],
  [91, { name: 'red', bright: true }],
  [92, { name: 'green', bright: true }],
  [93, { name: 'yellow', bright: true }],
  [94, { name: 'blue', bright: true }],
  [95, { name: 'magenta', bright: true }],
  [96, { name: 'cyan', bright: true }],
  [97, { name: 'white', bright: true }],
]);

/** The style a run draws with, carried across the text as the escape sets it. */
interface Style {
  colour: string | null;
  bright: boolean;
  bold: boolean;
  dim: boolean;
  italic: boolean;
  underline: boolean;
}

function defaultStyle(): Style {
  return { colour: null, bright: false, bold: false, dim: false, italic: false, underline: false };
}

/** The classes `style` draws with, in the one order the sheet's rules assume. */
function classesOf(style: Style): string {
  const out: string[] = [];
  if (style.colour !== null) out.push(`ansi-${style.bright ? 'bright-' : ''}${style.colour}`);
  if (style.bold) out.push('ansi-bold');
  if (style.dim) out.push('ansi-dim');
  if (style.italic) out.push('ansi-italic');
  if (style.underline) out.push('ansi-underline');
  return out.join(' ');
}

/** An SGR parameter string as its numbers; an empty parameter is the reset's zero. */
function sgrParams(raw: string): number[] {
  return raw === '' ? [] : raw.split(';').map((part) => (part === '' ? 0 : Number(part)));
}

/**
 * Apply one SGR parameter list to `style`, mutating it.
 *
 * **The extended-colour payload is consumed as a UNIT.** `38`, `48` and `58`
 * introduce a colour written as further numbers - `38;5;n` a palette index,
 * `38;2;r;g;b` a literal one - and those numbers are not parameters of their
 * own. Fed to the arms below one by one, `38;5;1` would set bold, `38;5;0`
 * would reset the whole style, and `38;2;31;31;31` would paint red: three
 * wrong draws for the tools that emit 256-colour or RGB at all, and `58` (the
 * underline half) the same. The payload is therefore skipped whole, and none
 * of them are drawn here - the theme has no token for an arbitrary colour.
 *
 * Unknown parameters are ignored on purpose: a code this page has no style for
 * changes nothing rather than guessing one.
 */
function applySgr(style: Style, params: number[]): void {
  const list = params.length === 0 ? [0] : params;
  for (let at = 0; at < list.length; at += 1) {
    const param = list[at] ?? 0;
    if (param === 38 || param === 48 || param === 58) {
      const kind = list[at + 1];
      // `5` carries one more number and `2` three; anything else is a number
      // whose reading this build does not know, skipped the same way.
      at += kind === 5 ? 2 : kind === 2 ? 4 : 1;
      continue;
    }
    if (param === 0) Object.assign(style, defaultStyle());
    else if (param === 1) style.bold = true;
    else if (param === 2) style.dim = true;
    else if (param === 3) style.italic = true;
    else if (param === 4) style.underline = true;
    else if (param === 22) {
      style.bold = false;
      style.dim = false;
    } else if (param === 23) style.italic = false;
    else if (param === 24) style.underline = false;
    else if (param === 39 || param === 99) {
      style.colour = null;
      style.bright = false;
    } else {
      const named = FOREGROUND.get(param);
      if (named !== undefined) {
        style.colour = named.name;
        style.bright = named.bright;
      }
    }
  }
}

/**
 * `text` as the runs a box draws: escape sequences read into styles, controls
 * a browser cannot obey dropped, layout bytes kept.
 */
export function ansiRuns(text: string): AnsiRun[] {
  const runs: AnsiRun[] = [];
  const style = defaultStyle();
  let current = '';
  let currentCls: string | null = null;
  const push = (): void => {
    if (current !== '') runs.push({ text: current, cls: currentCls ?? '' });
    current = '';
    currentCls = null;
  };
  for (let at = 0; at < text.length;) {
    const code = text.charCodeAt(at);
    if (code === ESCAPE) {
      const sequence = sequenceAt(text, at);
      if (sequence.sgr !== null) {
        // Only a style that actually MOVES closes the run: a sequence that
        // leaves the look as it was is part of the same run, which is what
        // keeps a command's repeated colour codes from splitting the text.
        const before = classesOf(style);
        applySgr(style, sgrParams(sequence.sgr));
        if (classesOf(style) !== before) push();
      }
      at = sequence.end;
      continue;
    }
    // Tab and newline are layout the writer meant; every other control is an
    // instruction this page cannot obey, so it is dropped rather than drawn.
    if (code < 0x20 ? code === TAB || code === LINE_FEED : code !== DELETE) {
      const cls = classesOf(style);
      if (current !== '' && cls !== currentCls) push();
      currentCls = cls;
      current += text[at];
    }
    at += 1;
  }
  push();
  return runs;
}
