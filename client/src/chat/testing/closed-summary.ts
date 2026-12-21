import { expect } from 'vitest';

/** What a closed disclosure row carries, and what its open draws instead. */
interface ClosedSummary {
  /** The row rendered closed, with no `open` prop (the production default). */
  closed: string;
  /** The row rendered open, where the case draws it open. */
  open?: string;
  /** What the closed row states on its summary. */
  shown?: Array<[message: string, text: string]>;
  /** Body markup the closed row must not carry after its summary. */
  hidden: Array<[message: string, text: string]>;
  /** Body markup the open row draws. */
  drawn?: Array<[message: string, text: string]>;
}

/**
 * A closed row carries its summary (ending in a `</summary>` closing tag) and
 * nothing else, and its body draws only onto the open - the rows say what each
 * surface shows and hides.
 */
export function closedSummary({
  closed,
  open,
  shown = [],
  hidden,
  drawn = [],
}: ClosedSummary): void {
  for (const [message, text] of shown) expect(closed, message).toContain(text);
  const at = closed.indexOf('</summary>');
  expect(at, `closed row has a </summary> closing tag: ${closed}`).toBeGreaterThan(-1);
  const under = closed.slice(at + '</summary>'.length);
  for (const [message, text] of hidden) expect(under, message).not.toContain(text);
  for (const [message, text] of drawn) expect(open ?? '', message).toContain(text);
}
