import { describe, expect, it } from 'vitest';

import { REFUSED_ANSWER, answerLabel, handoffTitle } from './ask';

describe('the hand-off title and answer word', () => {
  it('names the kind and appends the subject when there is one', () => {
    expect(handoffTitle('browser', 'tab 2')).toBe('browser hand-off · tab 2');
    expect(handoffTitle('terminal', 'terminal 1')).toBe('terminal hand-off · terminal 1');
    expect(handoffTitle('document', 'plan')).toBe('document hand-off · plan');
  });

  it('leaves the title at the kind when the subject is absent or blank', () => {
    expect(handoffTitle('browser', null)).toBe('browser hand-off');
    expect(handoffTitle('terminal', '   ')).toBe('terminal hand-off');
    expect(handoffTitle('document', '')).toBe('document hand-off');
  });

  it('names Approve for a document and Done for the other two', () => {
    expect(answerLabel('document'), 'a document is approved').toBe('Approve');
    expect(answerLabel('browser'), 'a browser hand-off is done').toBe('Done');
    expect(answerLabel('terminal'), 'and so is a terminal one').toBe('Done');
  });

  it('carries the refusal an unsent answer draws', () => {
    expect(REFUSED_ANSWER).toEqual({ tone: 'bad', text: 'Not sent - the connection is down.' });
  });
});
