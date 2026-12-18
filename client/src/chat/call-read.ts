/**
 * Ask the core for a call's own output, and watch a running call's output
 * over the connection.
 *
 * Extracted from `Chat.svelte` so the wiring between the gate, the dispatch,
 * the release and the watches is tested against the same code the page runs.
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

/**
 * Start or stop watching `callId`'s output over `connection`.
 *
 * A state assertion rather than a request: set semantics on the server, and
 * nothing answers it.
 */
export function watchCallOutput(
  connection: Pick<Connection, 'watchCallOutput'>,
  slot: SessionSlot,
  callId: string,
  watch: boolean,
): void {
  connection.watchCallOutput(slot, callId, watch);
}

/**
 * The tail watches a column's open running call rows hold on one connection.
 *
 * A watch is connection-scoped and accepted only for a seat this connection
 * subscribes: a reconnect is a new connection whose server knows no watch for
 * the row, and a watch frame that crosses before the seat's re-subscribe is
 * admitted is dropped. So set's watched ids are re-armed when the seat's own
 * snapshot (an ask answer or a pushed record) says the subscription is
 * admitted. dispose stops listening and stops any watch still held.
 */
export function callOutputWatches(
  connection: Pick<Connection, 'watchCallOutput' | 'onMessage'>,
  slot: SessionSlot,
): { set: (callId: string, watch: boolean) => void; dispose: () => void } {
  const watched = new Set<string>();
  const seat = subjectKey({ session: slot });
  const stop = connection.onMessage((message) => {
    if (message.kind !== 'snapshot') return;
    if (subjectKey(message.subject) !== seat) return;
    for (const callId of watched) watchCallOutput(connection, slot, callId, true);
  });
  return {
    set: (callId: string, watch: boolean): void => {
      if (watch) watched.add(callId);
      else watched.delete(callId);
      watchCallOutput(connection, slot, callId, watch);
    },
    dispose: (): void => {
      stop();
      for (const callId of watched) watchCallOutput(connection, slot, callId, false);
      watched.clear();
    },
  };
}
