/**
 * The voice tests' shared stands: a speaker that records what it played and
 * finishes only when told to, and a pump for the player's promise chain.
 */

import type { Speaker } from './playback.svelte';

/** A speaker that records what it played and finishes only when told to. */
export class FakeSpeaker implements Speaker {
  played: { pcm: number[]; rate: number }[] = [];
  unlocked = 0;
  stopped = 0;
  closed = false;
  private readonly endings: (() => void)[] = [];

  unlock(): Promise<void> {
    this.unlocked += 1;
    return Promise.resolve();
  }

  async play(pcm: Int16Array, rate: number): Promise<void> {
    this.played.push({ pcm: Array.from(pcm), rate });
    await new Promise<void>((resolve) => this.endings.push(resolve));
  }

  stop(): void {
    this.stopped += 1;
    this.finish();
  }

  close(): void {
    this.closed = true;
  }

  /** Let the clip sounding now end. */
  finish(): void {
    this.endings.shift()?.();
  }
}

/** Let the player's own promise chain run. */
export async function settle(): Promise<void> {
  for (let at = 0; at < 10; at += 1) await Promise.resolve();
}
