// @vitest-environment jsdom
import { createRawSnippet, flushSync, mount, unmount } from 'svelte';
import { afterEach, describe, expect, it, vi } from 'vitest';

import type { Dictation } from '../composer/dictate.svelte';
import type { Take } from '../composer/wire';
import { terminalRecord } from '../terminal/record.svelte';
import HandoffAsk from './HandoffAsk.svelte';

let app: ReturnType<typeof mount> | null = null;

afterEach(() => {
  if (app !== null) void unmount(app);
  app = null;
  terminalRecord.seat = null;
  document.body.innerHTML = '';
});

/** A take the deck's note row draws while it runs. */
const running: Take = {
  phase: 'recording',
  levels: [0.2, 0.4, 0.3],
  peakDb: -18,
  progress: { done: 0, total: null },
  elapsedMs: 2400,
  floorDb: -55,
};

/** One docked deck, mounted with an answerable ask and whatever the test overrides. */
function drawn(over: Record<string, unknown> = {}): HTMLElement {
  app = mount(HandoffAsk, {
    target: document.body,
    props: {
      reason: 'Sign in to the staging console and tell me what the queue shows.',
      onprimary: () => {},
      ...over,
    },
  });
  flushSync();
  return document.body;
}

/** The button in the deck's action row whose label is `label`, if drawn. */
function action(body: HTMLElement, label: string): HTMLButtonElement | null {
  const found = [...body.querySelectorAll<HTMLButtonElement>('.hf-acts-row button')].find(
    (button) => button.textContent?.trim() === label,
  );
  return found ?? null;
}

/** Type into the deck's note field, as the reader's keystrokes do. */
function type(body: HTMLElement, text: string): void {
  const field = body.querySelector<HTMLTextAreaElement>('.hf-field');
  if (field === null) throw new Error('the deck drew no note field');
  field.value = text;
  field.dispatchEvent(new Event('input', { bubbles: true }));
  flushSync();
}

describe('the shared hand-off ask deck', () => {
  it('draws the reason verbatim, and nothing when it has no words', () => {
    const words = 'Sign in to the staging console and tell me what the queue shows.';
    const body = drawn({ reason: words });
    expect(body.querySelector('.hf-reason')?.textContent, 'the ask is read in full').toContain(
      words,
    );
    expect(body.querySelector('.hf-reason .tag')?.textContent, 'the row is marked as the ask').toBe(
      'ask',
    );
    if (app !== null) void unmount(app);
    app = null;
    document.body.innerHTML = '';

    expect(drawn({ reason: null }).querySelector('.hf-reason'), 'no words, no row').toBeNull();
    if (app !== null) void unmount(app);
    app = null;
    document.body.innerHTML = '';
    expect(
      drawn({ reason: '   ' }).querySelector('.hf-reason'),
      'a blank ask is no ask',
    ).toBeNull();
  });

  it('draws the microphone open with its ring, and a status line in its tone', () => {
    const opening = drawn({ opening: true });
    expect(
      opening.querySelector('.hf-line .hf-ring'),
      'an open says it is working with the ring',
    ).not.toBeNull();
    expect(opening.querySelector('.hf-line')?.textContent).toContain('opening the microphone...');

    if (app !== null) void unmount(app);
    app = null;
    document.body.innerHTML = '';

    const refused = drawn({ line: { tone: 'bad', text: 'Not sent - the connection is down.' } });
    const line = refused.querySelector('.hf-line');
    expect(line?.textContent, 'the refusal is drawn above the row').toContain(
      'Not sent - the connection is down.',
    );
    expect(line?.classList.contains('bad'), 'and carries its tone').toBe(true);
  });

  it('keeps the status line visible while the microphone opens', () => {
    const body = drawn({
      opening: true,
      line: { tone: 'bad', text: 'the microphone did not open' },
    });
    const shown = body.querySelector('.hf-line');
    expect(shown?.textContent, 'a line arriving during the opening stays visible').toContain(
      'the microphone did not open',
    );
    expect(shown?.classList.contains('bad'), 'and carries its tone').toBe(true);
    expect(body.querySelector('.hf-ring'), 'the opening row yields to the line').toBeNull();
  });

  it('calls onenter on Enter in a one-row note field, and not in a taller one', () => {
    const onenter = vi.fn();
    const body = drawn({ onenter });
    const field = body.querySelector<HTMLTextAreaElement>('.hf-field');
    if (field === null) throw new Error('the deck drew no note field');
    const event = new KeyboardEvent('keydown', {
      key: 'Enter',
      bubbles: true,
      cancelable: true,
    });
    field.dispatchEvent(event);
    flushSync();
    expect(onenter, 'Enter is the send door').toHaveBeenCalledTimes(1);
    expect(event.defaultPrevented, 'and does not open a newline').toBe(true);

    if (app !== null) void unmount(app);
    app = null;
    document.body.innerHTML = '';

    const tallerEnter = vi.fn();
    const taller = drawn({ onenter: tallerEnter, rows: 2 });
    const box = taller.querySelector<HTMLTextAreaElement>('.hf-field');
    box?.dispatchEvent(
      new KeyboardEvent('keydown', { key: 'Enter', bubbles: true, cancelable: true }),
    );
    flushSync();
    expect(tallerEnter, 'a multi-line note keeps Enter for a newline').not.toHaveBeenCalled();
  });

  it('shows send feedback only once the note has words, unless always is asked for', () => {
    const onfeedback = vi.fn();
    const body = drawn({ onfeedback });
    expect(action(body, 'send feedback'), 'an empty note offers no feedback').toBeNull();

    type(body, '  the queue is stuck  ');
    const feedback = action(body, 'send feedback');
    expect(feedback, 'the words bring the feedback door').not.toBeNull();
    feedback?.click();
    expect(onfeedback, 'and it sends the trimmed words').toHaveBeenCalledWith('the queue is stuck');

    if (app !== null) void unmount(app);
    app = null;
    document.body.innerHTML = '';

    const always = vi.fn();
    const fixed = drawn({ onfeedback: always, showFeedback: 'always' });
    const door = action(fixed, 'send feedback');
    expect(door, 'a document keeps the door beside Approve with no words').not.toBeNull();
    door?.click();
    expect(
      always,
      'an empty press forwards empty words for the caller to gate',
    ).toHaveBeenCalledWith('');
  });

  it('hides the whole answer row when the surface cannot answer', () => {
    const body = drawn({
      answers: false,
      onfeedback: () => {},
      onnotnow: () => {},
      showFeedback: 'always',
    });
    expect(body.querySelector('.hf-acts-row'), 'no action row').toBeNull();
    expect(
      body.querySelector('.hf-field'),
      'the note field still holds the page words',
    ).not.toBeNull();
  });

  it('carries the stored words to Done, send feedback and Not now', () => {
    const onprimary = vi.fn();
    const onfeedback = vi.fn();
    const onnotnow = vi.fn();
    const body = drawn({
      onprimary,
      onfeedback,
      onnotnow,
      notes: '  the staging chip is missing  ',
    });
    action(body, 'Done')?.click();
    action(body, 'send feedback')?.click();
    action(body, 'Not now')?.click();
    expect(onprimary, 'Done carries the words').toHaveBeenCalledWith('the staging chip is missing');
    expect(onfeedback, 'feedback carries them too').toHaveBeenCalledWith(
      'the staging chip is missing',
    );
    expect(onnotnow, 'and so does Not now').toHaveBeenCalledWith('the staging chip is missing');
  });

  it('takes the labels and disabled states the surface names', () => {
    const body = drawn({
      primaryLabel: 'Approve',
      feedbackLabel: 'send back',
      primaryDisabled: true,
      feedbackDisabled: true,
      notNowDisabled: true,
      onfeedback: () => {},
      onnotnow: () => {},
      notes: 'words',
    });
    expect(action(body, 'Approve')?.disabled, 'a disabled primary is drawn dead').toBe(true);
    expect(action(body, 'send back')?.disabled, 'and a disabled feedback too').toBe(true);
    expect(action(body, 'Not now')?.disabled, 'and a held Not now too').toBe(true);
  });

  it('moves focus off a pressed answer that goes disabled in place', () => {
    app = mount(HandoffAsk, {
      target: document.body,
      props: {
        reason: 'Sign in to the staging console.',
        onprimary: () => {},
        get primaryDisabled() {
          return terminalRecord.seat !== null;
        },
      },
    });
    flushSync();
    const body = document.body;
    const done = action(body, 'Done');
    if (done === null) throw new Error('the deck drew no Done');
    done.focus();
    flushSync();
    expect(document.activeElement, 'precondition: Done holds focus').toBe(done);

    terminalRecord.seat = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
    flushSync();

    expect(done.disabled, 'precondition: the pressed control is disabled in place').toBe(true);
    const active = document.activeElement;
    expect(active, 'focus does not fall to the page body').not.toBe(document.body);
    expect(
      active === body.querySelector('.hf-ask') || active === body.querySelector('.hf-field'),
      'focus moves to the deck root or its note field',
    ).toBe(true);
  });

  it('presses the microphone through the shared dictation control', () => {
    const onpress = vi.fn();
    const toggle = vi.fn();
    const dictate = { take: null, held: false, panel: false, toggle } as unknown as Dictation;
    const body = drawn({ dictation: true, dictate, onpress });
    const mic = body.querySelector<HTMLButtonElement>('.mic');
    if (mic === null) throw new Error('the deck drew no mic');
    mic.click();
    flushSync();
    expect(onpress, 'the press reaches the surface').toHaveBeenCalledTimes(1);
    expect(toggle, 'and toggles the take').toHaveBeenCalledTimes(1);
  });

  it('swaps the field for the running take card, and its cancel calls onabandon', () => {
    const onabandon = vi.fn();
    const body = drawn({ phase: 'recording', take: running, onabandon });
    expect(body.querySelector('.hf-ask .tc'), 'the take card takes the note row').not.toBeNull();
    expect(body.querySelector('.hf-field'), 'and the field is gone').toBeNull();
    const cancel = body.querySelector<HTMLButtonElement>('[aria-label="abandon the take"]');
    if (cancel === null) throw new Error('the card drew no cancel');
    cancel.click();
    expect(onabandon, 'cancel abandons the take').toHaveBeenCalledTimes(1);
  });

  it('returns deck focus when the take card swaps with the field', async () => {
    app = mount(HandoffAsk, {
      target: document.body,
      props: {
        reason: 'Sign in to the staging console.',
        onprimary: () => {},
        take: running,
        onabandon: () => {},
        get phase(): 'recording' | null {
          return terminalRecord.seat !== null ? 'recording' : null;
        },
      },
    });
    flushSync();
    const body = document.body;
    const field = body.querySelector<HTMLTextAreaElement>('.hf-field');
    if (field === null) throw new Error('the deck drew no note field');
    field.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the note field holds focus').toBe(field);

    terminalRecord.seat = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };
    flushSync();

    expect(field.isConnected, 'the take card replaced the field').toBe(false);
    await vi.waitFor(() => {
      const active = document.activeElement;
      const cancel = body.querySelector('[aria-label="abandon the take"]');
      expect(active, 'focus does not fall to the page body').not.toBe(document.body);
      expect(
        active === body.querySelector('.hf-ask') || active === cancel,
        'the take card or the deck root takes the focus',
      ).toBe(true);
    });

    const cancel = body.querySelector<HTMLButtonElement>('[aria-label="abandon the take"]');
    if (cancel === null) throw new Error('the card drew no cancel');
    cancel.focus();
    flushSync();
    expect(document.activeElement, 'precondition: the cancel door holds focus').toBe(cancel);

    terminalRecord.seat = null;
    flushSync();

    expect(cancel.isConnected, 'cancelling the take brought the field back').toBe(false);
    await vi.waitFor(() => {
      expect(document.activeElement, 'the note field takes the focus back').toBe(
        body.querySelector('.hf-field'),
      );
    });
    expect(document.activeElement, 'not the page body').not.toBe(document.body);
  });

  it('draws the hint and its warning tone, and the surface panel slot', () => {
    const panel = createRawSnippet(() => ({ render: () => '<span class="panel">settings</span>' }));
    const body = drawn({ hint: 'approve may carry this empty', hintWarn: true, panel });
    const hint = body.querySelector('.hf-hint');
    expect(hint?.textContent).toBe('approve may carry this empty');
    expect(hint?.classList.contains('warn'), 'the warning hint is marked').toBe(true);
    expect(body.querySelector('.panel'), 'the panel snippet draws beside the deck').not.toBeNull();
  });
});
