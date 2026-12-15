/**
 * The output a call's read answered with, held until the conversation that
 * asked for it goes.
 *
 * **Answers are keyed by the call's own id, and deliberately not by the
 * turn.** The answer is asked for by the row that opened (`Call.svelte`),
 * which knows the id it asked with and nothing about the seat - and a call id
 * is unique the way a tool_use id is, so the seat is carried beside the
 * answer rather than in the key, which is what lets a swap drop exactly the
 * going occupant's answers.
 *
 * Outstanding asks are keyed per seat and call id as a queue of grants
 * instead, each carrying a token unique to it and whether it was final: the
 * server answers a connection's reads in ask order (`Answer::Ordered`), and
 * the answer carries no token on the wire, so `post` retires the oldest
 * pending grant for the call. A late answer for an overwritten or superseded
 * grant therefore retires its own entry and leaves a newer grant standing; a
 * release removes only the grant whose token it names, so a late rejection
 * cannot clear a newer ask either.
 *
 * The ask queues are a plain `Map`, deliberately not reactive: reading them
 * must never be a tracked dependency of a component effect, or every posted
 * answer would re-run the effect that asks.
 *
 * Held here rather than folded into the conversation because no page carries
 * it: it is the answer to an ask, not a frame of the transcript, so a resume
 * re-asks rather than re-reading it.
 */

import { SvelteMap } from 'svelte/reactivity';

import type { CallOutput } from '../wire/call-output';

/**
 * How long an outstanding ask stands, in milliseconds: a lost answer must not
 * freeze a row. An ask at or past this age is treated as stale and replaced
 * by the next ask; marks are not cleared by age alone.
 */
export const ASK_STALE_MS = 5000;

/** One answer, with the seat that asked for it. */
interface Held {
  seat: string;
  output: CallOutput;
}

/** One outstanding ask, with the token it was granted and whether it is final. */
interface Asked {
  token: number;
  at: number;
  final: boolean;
}

/**
 * A plain `Map`, deliberately not reactive: the ask queues are read inside
 * component effects, and a `SvelteMap` would make every posted answer
 * invalidate them.
 */
function plainMap<K, V>(): Map<K, V> {
  return new Map<K, V>();
}

/** One per client, as the seat records are: an answer outlives the row drawing it. */
export class Outputs {
  #held = new SvelteMap<string, Held>();
  #asked = plainMap<string, Map<string, Asked[]>>();
  #nextToken = 1;

  /**
   * Whether this ask for `callId` may go out, answering its token when it
   * may and `null` when it may not.
   *
   * The page's read asks for one call's output; at most one fresh grant is
   * outstanding per seat and call until its answer, a failed send, or the
   * [`ASK_STALE_MS`] stale bound. A clock that went backwards is stale too,
   * so a negative age never reads as fresh.
   *
   * A final ask (the one a settling call makes) supersedes a fresh non-final
   * grant, while a fresh final grant refuses every ask, final or not, so
   * repeated opens of a settled row cannot dispatch without end.
   */
  ask(seat: string, callId: string, now: number = Date.now(), supersede = false): number | null {
    const pending = this.#asked.get(seat)?.get(callId);
    const latest = pending === undefined ? undefined : pending[pending.length - 1];
    const stale = latest !== undefined && (now < latest.at || now - latest.at >= ASK_STALE_MS);
    if (latest !== undefined && !stale && (!supersede || latest.final)) return null;
    const token = this.#nextToken++;
    let calls = this.#asked.get(seat);
    if (calls === undefined) {
      calls = plainMap();
      this.#asked.set(seat, calls);
    }
    let queue = calls.get(callId);
    if (queue === undefined) {
      queue = [];
      calls.set(callId, queue);
    }
    queue.push({ token, at: now, final: supersede });
    return token;
  }

  /**
   * A send failed or threw: the ask may be made again at once.
   *
   * Only the grant named by `token` is removed, so a late release cannot
   * drop a newer ask that has since taken the mark.
   */
  release(seat: string, callId: string, token: number): void {
    const calls = this.#asked.get(seat);
    if (calls === undefined) return;
    const queue = calls.get(callId);
    if (queue === undefined) return;
    const at = queue.findIndex((asked) => asked.token === token);
    if (at === -1) return;
    queue.splice(at, 1);
    if (queue.length === 0) calls.delete(callId);
    if (calls.size === 0) this.#asked.delete(seat);
  }

  /** What the read for `callId` answered, or `undefined` while none has. */
  of(callId: string): CallOutput | undefined {
    return this.#held.get(callId)?.output;
  }

  /**
   * Record an answer for a call of `seat`. A later answer takes the old one's place.
   *
   * The answer carries no token on the wire, so it retires the oldest pending
   * grant for the call: the server answers a connection's reads in ask order
   * (`Answer::Ordered`). A late answer for an overwritten or superseded grant
   * therefore retires its own entry and leaves a newer grant standing.
   */
  post(seat: string, callId: string, output: CallOutput): void {
    const calls = this.#asked.get(seat);
    if (calls !== undefined) {
      const queue = calls.get(callId);
      if (queue !== undefined) {
        queue.shift();
        if (queue.length === 0) calls.delete(callId);
        if (calls.size === 0) this.#asked.delete(seat);
      }
    }
    this.#held.set(callId, { seat, output });
  }

  /** A conversation is gone - a swap replaced its occupant: its answers and asks go with it. */
  clear(seat: string): void {
    for (const [callId, held] of [...this.#held]) {
      if (held.seat === seat) this.#held.delete(callId);
    }
    this.#asked.delete(seat);
  }
}

export const outputs = new Outputs();
