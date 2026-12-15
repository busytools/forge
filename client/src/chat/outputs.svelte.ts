/**
 * The output a call's read answered with, held until the conversation that
 * asked for it goes.
 *
 * **Keyed by the call's own id, and deliberately not by the turn.** The
 * answer is asked for by the row that opened (`Call.svelte`), which knows
 * the id it asked with and nothing about the seat - and a call id is unique
 * the way a tool_use id is, so the seat is carried beside the answer rather
 * than in the key, which is what lets a swap drop exactly the going
 * occupant's answers.
 *
 * Held here rather than folded into the conversation because no page carries
 * it: it is the answer to an ask, not a frame of the transcript, so a resume
 * re-asks rather than re-reading it.
 */

import { SvelteMap } from 'svelte/reactivity';

import type { CallOutput } from '../wire/call-output';

/**
 * How long an outstanding ask stands, in milliseconds: a lost answer must not
 * freeze a row, so a mark older than this may be asked again.
 */
export const ASK_STALE_MS = 5000;

/** One answer, with the seat that asked for it. */
interface Held {
  seat: string;
  output: CallOutput;
}

/** One per client, as the seat records are: an answer outlives the row drawing it. */
class Outputs {
  #held = new SvelteMap<string, Held>();
  #asked = new Map<string, { seat: string; at: number }>();

  /**
   * Whether this ask for `callId` may go out.
   *
   * The page's read asks for one call's output; at most one is outstanding
   * until its answer, a failed send, or the [`ASK_STALE_MS`] stale bound. A
   * final ask (the one a settling call makes) supersedes a mark still
   * standing.
   */
  ask(seat: string, callId: string, now: number = Date.now(), supersede = false): boolean {
    const asked = this.#asked.get(callId);
    if (!supersede && asked !== undefined && now - asked.at < ASK_STALE_MS) return false;
    this.#asked.set(callId, { seat, at: now });
    return true;
  }

  /** A send failed or threw: the ask may be made again at once. */
  release(callId: string): void {
    this.#asked.delete(callId);
  }

  /** What the read for `callId` answered, or `undefined` while none has. */
  of(callId: string): CallOutput | undefined {
    return this.#held.get(callId)?.output;
  }

  /** Record an answer for a call of `seat`. A later answer takes the old one's place. */
  post(seat: string, callId: string, output: CallOutput): void {
    this.#asked.delete(callId);
    this.#held.set(callId, { seat, output });
  }

  /** A conversation is gone - a swap replaced its occupant: its answers and asks go with it. */
  clear(seat: string): void {
    for (const [callId, held] of [...this.#held]) {
      if (held.seat === seat) this.#held.delete(callId);
    }
    for (const [callId, asked] of [...this.#asked]) {
      if (asked.seat === seat) this.#asked.delete(callId);
    }
  }
}

export const outputs = new Outputs();
