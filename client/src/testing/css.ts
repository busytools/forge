/**
 * The one CSS text reader the client's sheet tests share.
 *
 * Every sheet-reading test asks the same questions of a stylesheet: which rules
 * it holds, which at-rules enclose each rule, and what a rule's body declares.
 * The copies this replaces disagreed on comment stripping, selector list
 * splitting (a comma inside `:is(a, b)` stays one member), at-rule nesting,
 * line-start matching and statement at-rules; this walk answers them once and
 * each caller projects the record it needs.
 *
 * **Quoted values are not parsed.** The walk tracks braces, semicolons and
 * commas, not CSS string literals or backslash escapes, so a quoted value
 * holding one of those characters (or a comment marker) would be misread. No
 * sheet or drawing this suite reads carries one; tracking quotes and escapes
 * is a separate parser improvement.
 */

/** One style rule read from CSS text. */
export interface CssRule {
  /** The whole selector head as written, trimmed, whitespace collapsed to one space. */
  selector: string;
  /** The selector list split on commas outside `()` and `[]`, each member trimmed and collapsed. */
  selectors: string[];
  /** The declarations between the braces, comments removed when `comments` is set. */
  body: string;
  /** `body` split on `;`, each declaration trimmed, empties dropped. */
  declarations: string[];
  /** Enclosing at-rule preludes, outermost first, whitespace collapsed; empty at top level. */
  preludes: string[];
  /** Whether the selector heads its own line: only whitespace precedes it on that line. */
  lineStart: boolean;
}

/** Options for `cssRules`. */
export interface CssParseOptions {
  /** Remove block comments before walking; default true. */
  comments?: boolean;
}

/** A CSS text with its block comments removed. */
export function withoutCssComments(css: string): string {
  return css.replace(/\/\*[\s\S]*?\*\//g, '');
}

/** A selector list split on commas outside `()` and `[]`, each member trimmed and collapsed. */
export function selectorMembers(head: string): string[] {
  const members: string[] = [];
  let depth = 0;
  let from = 0;
  for (let at = 0; at < head.length; at += 1) {
    const char = head.charAt(at);
    if (char === '(' || char === '[') depth += 1;
    else if (char === ')' || char === ']') depth -= 1;
    else if (char === ',' && depth === 0) {
      members.push(head.slice(from, at));
      from = at + 1;
    }
  }
  members.push(head.slice(from));
  return members
    .map((member) => member.trim().replace(/\s+/g, ' '))
    .filter((member) => member !== '');
}

/**
 * Every style rule in `css`, in source order, at any nesting depth.
 *
 * A statement at-rule (`@import ...;`) ends at its semicolon and never becomes
 * a selector or a prelude. An at-rule block contributes its prelude to the
 * rules inside it and is not itself returned.
 */
export function cssRules(css: string, options: CssParseOptions = {}): CssRule[] {
  const code = options.comments === false ? css : withoutCssComments(css);
  const rules: CssRule[] = [];
  const open: string[] = [];
  let held = '';
  let heldStart = 0;
  let at = 0;
  while (at < code.length) {
    const char = code.charAt(at);
    if (char === ';' && held.trim().startsWith('@')) {
      held = '';
      at += 1;
      continue;
    }
    if (char === '{') {
      const rawHead = held;
      const head = rawHead.trim().replace(/\s+/g, ' ');
      const trimStart = heldStart + (rawHead.length - rawHead.trimStart().length);
      held = '';
      at += 1;
      if (head.startsWith('@')) {
        open.push(head);
        continue;
      }
      let depth = 1;
      const from = at;
      while (at < code.length && depth > 0) {
        if (code.charAt(at) === '{') depth += 1;
        else if (code.charAt(at) === '}') depth -= 1;
        at += 1;
      }
      const body = code.slice(from, at - 1);
      let lineStart = true;
      for (let back = trimStart - 1; back >= 0; back -= 1) {
        const before = code.charAt(back);
        if (before === '\n') break;
        if (!/\s/.test(before)) {
          lineStart = false;
          break;
        }
      }
      rules.push({
        selector: head,
        selectors: selectorMembers(head),
        body,
        declarations: body
          .split(';')
          .map((declaration) => declaration.trim())
          .filter((declaration) => declaration !== ''),
        preludes: [...open],
        lineStart,
      });
      continue;
    }
    if (char === '}') {
      open.pop();
      held = '';
      heldStart = at + 1;
      at += 1;
      continue;
    }
    if (held === '') heldStart = at;
    held += char;
    at += 1;
  }
  return rules;
}

/** WCAG 2.1 relative luminance of a `#rrggbb` value. */
export function luminance(hex: string): number {
  const channel = (at: number): number => {
    const c = Number.parseInt(hex.slice(at, at + 2), 16) / 255;
    return c <= 0.04045 ? c / 12.92 : ((c + 0.055) / 1.055) ** 2.4;
  };
  return 0.2126 * channel(1) + 0.7152 * channel(3) + 0.0722 * channel(5);
}

/** WCAG 2.1 contrast between two `#rrggbb` values: 1 at parity, 21 at worst. */
export function contrast(a: string, b: string): number {
  const x = luminance(a);
  const y = luminance(b);
  const [hi, lo] = x > y ? [x, y] : [y, x];
  return (hi + 0.05) / (lo + 0.05);
}
