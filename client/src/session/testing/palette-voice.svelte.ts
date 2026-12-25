/**
 * The palette's stub dictation and voice for the tests that draw it without a
 * page: the type the palette's voice carries, with no microphone and no
 * socket behind it.
 *
 * Shared by the palette's own mount test and the a11y render so the stub's
 * shape lives once; the Router mount tests drive the real composer's voice.
 */

import { Dictation } from '../../composer/dictate.svelte';
import type { PaletteVoice } from '../../composer/palette-voice';
import type { Take } from '../../composer/wire';
import { DEFAULT_AXES } from '../../session/wire';
import type { SessionSlot } from '../../wire/types';

export const ORCHESTRATOR: SessionSlot = { org: 'TestOrg', project: 'proj', label: 'orchestrator' };

/**
 * The page's stub dictation: the type the palette's voice carries, with no
 * microphone and no socket behind it.
 */
export function stubDictation(slot: SessionSlot = ORCHESTRATOR): Dictation {
  return new Dictation({
    connection: () => ({
      dispatch: () => Promise.resolve(null),
      frame: () => true,
      onMessage: () => () => {},
      onStatus: () => () => {},
      status: () => 'open' as const,
    }),
    seat: () => slot,
    surface: 'composer',
    shown: () => false,
    options: () => DEFAULT_AXES,
    device: () => null,
    capture: () => Promise.reject(new Error('not used')),
    onStart: () => {},
    onLine: () => {},
    onRefused: () => {},
  });
}

export const STUB_TAKE: Take = {
  phase: 'recording',
  levels: [],
  peakDb: -50,
  progress: { done: 0, total: null },
  elapsedMs: 0,
  floorDb: -50,
};

export function stubVoice(
  over: Partial<PaletteVoice> = {},
  slot: SessionSlot = ORCHESTRATOR,
): PaletteVoice {
  const dictate = stubDictation(slot);
  return {
    dictate,
    offered: true,
    active: false,
    take: null,
    phase: null,
    wire: null,
    silent: null,
    line: null,
    press: () => {},
    cancel: () => {},
    closed: () => {},
    dismiss: () => {},
    register: () => () => {},
    ...over,
  };
}
