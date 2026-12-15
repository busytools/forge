/**
 * Ask the core for a call's own output, gated by the outstanding-ask marks.
 *
 * Extracted from `Chat.svelte` so the wiring between the gate, the dispatch
 * and the release is tested against the same code the page runs.
 */

import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import type { Outputs } from './outputs.svelte';

/** The part of the outputs store the wiring reads and writes. */
export type CallOutputs = Pick<Outputs, 'ask' | 'release'>;

/**
 * Ask for `callId`'s output and dispatch the read when `outputs.ask` grants
 * it. A synchronous throw or a rejected dispatch promise releases the mark
 * with the token that granted it, so a late failure cannot drop a newer ask.
 */
export function readCallOutput(
  outputs: CallOutputs,
  connection: Pick<Connection, 'dispatch'>,
  seat: string,
  slot: SessionSlot,
  callId: string,
  final = false,
): void {
  const token = outputs.ask(seat, callId, Date.now(), final);
  if (token === null) return;
  try {
    const sent = connection.dispatch({ read_call_output: { key: slot, call_id: callId } }, slot);
    void Promise.resolve(sent).catch(() => outputs.release(seat, callId, token));
  } catch {
    outputs.release(seat, callId, token);
  }
}
