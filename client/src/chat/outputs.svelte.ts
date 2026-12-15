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
 * Outstanding asks are keyed per seat and call id instead, and carry a token
 * unique to the grant: a late rejection or answer for an overwritten ask, or
 * one from another seat, must not clear a mark that is not its own.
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

/** One outstanding ask, with the seat that made it and the token it was granted. */
interface Asked {
  seat: string;
  at: number;
  token: number;
}

/** One per client, as the seat records are: an answer outlives the row drawing it. */
export class Outputs {
  #held = new SvelteMap<string, Held>();
  #asked = new SvelteMap<string, SvelteMap<string, Asked>>();
  #nextToken = 1;

  /**
   * Whether this ask for `callId` may go out, answering its token when it
   * may and `null` when it may not.
   *
   * The page's read asks for one call's output; at most one is outstanding
   * per seat and call until its answer, a failed send, or the
   * [`ASK_STALE_MS`] stale bound. A clock that went backwards is stale too,
   * so a negative age never reads as fresh. A final ask (the one a settling
   * call makes) supersedes a mark still standing.
   */
  ask(seat: string, callId: string, now: number = Date.now(), supersede = false): number | null {
    const asked = this.#asked.get(seat)?.get(callId);
    const stale = asked !== undefined && (now < asked.at || now - asked.at >= ASK_STALE_MS);
    if (!supersede && asked !== undefined && !stale) return null;
    const token = this.#nextToken++;
    let marks = this.#asked.get(seat);
    if (marks === undefined) {
      marks = new SvelteMap();
      this.#asked.set(seat, marks);
    }
    marks.set(callId, { seat, at: now, token });
    return token;
  }

  /**
   * A send failed or threw: the ask may be made again at once.
   *
   * Only the grant named by `token` is cleared, so a late release cannot
   * drop a newer ask that has since taken the mark.
   */
  release(seat: string, callId: string, token: number): void {
    const marks = this.#asked.get(seat);
    if (marks === undefined) return;
    const asked = marks.get(callId);
    if (asked === undefined || asked.token !== token) return;
    marks.delete(callId);
    if (marks.size === 0) this.#asked.delete(seat);
  }

  /** What the read for `callId` answered, or `undefined` while none has. */
  of(callId: string): CallOutput | undefined {
    return this.#held.get(callId)?.output;
  }

  /** Record an answer for a call of `seat`. A later answer takes the old one's place. */
  post(seat: string, callId: string, output: CallOutput): void {
    const marks = this.#asked.get(seat);
    if (marks !== undefined) {
      marks.delete(callId);
      if (marks.size === 0) this.#asked.delete(seat);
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
