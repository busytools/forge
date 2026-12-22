/**
 * The shared handoff vocabulary: the three kinds of hand-off a person answers,
 * the tones their status lines take, and the words the bar and the dock card
 * give them.
 */

export type HandoffKind = 'browser' | 'terminal' | 'document';

export type HandoffTone = 'bad' | 'warn' | 'ok' | 'muted' | 'accent';

export interface HandoffLine {
  tone: HandoffTone;
  text: string;
}

/** Why an answer drawn in the deck is not on its way: the connection gave it no door. */
export const REFUSED_ANSWER: HandoffLine = {
  tone: 'bad',
  text: 'Not sent - the connection is down.',
};

/**
 * The bar's and the card's title: the kind, followed by the subject it is
 * about when it has one (`browser hand-off · tab 2`, `document hand-off · plan`).
 */
export function handoffTitle(kind: HandoffKind, subject: string | null): string {
  const stem =
    kind === 'browser'
      ? 'browser hand-off'
      : kind === 'terminal'
        ? 'terminal hand-off'
        : 'document hand-off';
  return subject === null || subject.trim() === '' ? stem : `${stem} · ${subject}`;
}

/** The primary answer's word: approving a document, finishing anything else. */
export function answerLabel(kind: HandoffKind): string {
  return kind === 'document' ? 'Approve' : 'Done';
}
