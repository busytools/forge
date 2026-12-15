/**
 * Ask the core for a call's own output, gated by the outstanding-ask marks.
 *
 * Extracted from `Chat.svelte` so the wiring between the gate, the dispatch
 * and the release is tested against the same code the page runs.
 */

import { subjectKey } from '../protocol';
import type { Connection } from '../socket';
import type { SessionSlot } from '../wire/types';
import type { Outputs } from './outputs.svelte';

/** The part of the outputs store the wiring reads and writes. */
export type CallOutputs = Pick<Outputs, 'ask' | 'release'>;

/**
 * Ask for `callId`'s output and dispatch the read when `outputs.ask` grants
 * it. A synchronous throw or a rejected dispatch promise releases the mark
 * with the token that granted it, so a late failure cannot drop a newer ask.
 *
 * The gate's seat key is derived from `slot` here, the same
 * `subjectKey({ session: slot })` the conversation keys its answers on, so
 * the page cannot pass a key that differs from the one `outputs.post` retires.
 */
export function readCallOutput(
  outputs: CallOutputs,
  connection: Pick<Connection, 'dispatch'>,
  slot: SessionSlot,
  callId: string,
  final = false,
): void {
  const seat = subjectKey({ session: slot });
  const token = outputs.ask(seat, callId, Date.now(), final);
  if (token === null) return;
  try {
    const sent = connection.dispatch({ read_call_output: { key: slot, call_id: callId } }, slot);
    void Promise.resolve(sent).catch(() => outputs.release(seat, callId, token));
  } catch {
    outputs.release(seat, callId, token);
  }
}
