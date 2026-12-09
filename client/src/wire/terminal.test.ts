import { describe, expect, it } from 'vitest';

import {
  TERMINAL_INPUT_TAG,
  TERMINAL_OUTPUT_TAG,
  terminalInputFrame,
  terminalOutputFrame,
  terminalStateFrom,
  terminalSummaryFrom,
} from './terminal';

describe('the terminal wire', () => {
  it('decodes one output frame as the id, the sequence and the bytes', () => {
    const bytes = new Uint8Array([TERMINAL_OUTPUT_TAG, 7, 0, 9, 0, 0, 0, 0x68, 0x69]);
    expect(terminalOutputFrame(bytes)).toEqual({
      id: 7,
      seq: 9,
      bytes: new Uint8Array([0x68, 0x69]),
    });
  });

  it('refuses a frame shorter than its header rather than drawing it', () => {
    expect(terminalOutputFrame(new Uint8Array([TERMINAL_OUTPUT_TAG, 1, 2]))).toBeNull();
  });

  it('builds one input frame as the tag, the id and the keystrokes', () => {
    expect(terminalInputFrame(3, new Uint8Array([0x6c, 0x73]))).toEqual(
      new Uint8Array([TERMINAL_INPUT_TAG, 3, 0, 0x6c, 0x73]),
    );
  });

  it('narrows a summary and keeps an unknown state on the safe side', () => {
    const summary = terminalSummaryFrom({
      id: 1,
      shell: '/bin/zsh',
      cwd: '/tmp',
      alive: true,
      state: { running: true, input_expected: { kind: 'password' } },
      held: false,
    });
    expect(summary?.shell).toBe('/bin/zsh');
    expect(summary?.state.running).toBe(true);
    expect(summary?.state.input_expected?.kind).toBe('password');
    expect(terminalSummaryFrom(null)).toBeNull();
  });

  it('treats an input kind it does not know as a prompt rather than a person wait', () => {
    const state = terminalStateFrom({
      running: false,
      input_expected: { kind: 'something-new' },
    });
    expect(state.input_expected?.kind).toBe('prompt');
  });
});
