/**
 * The playback queue: a clip starts the moment it arrives, each later one
 * follows the moment the last ends, and a reconnect throws the queue away
 * rather than playing speech from a seat nobody is watching any more.
 */

import { describe, expect, it } from 'vitest';

import { Playback } from './playback.svelte';
import { FakeSpeaker, settle } from './testing';

describe('the playback queue', () => {
  /** A browser holds a context created outside a gesture suspended, and a
   * clip scheduled on it is silent: the press wakes the device first. */
  it('wakes the audio device when a gesture asks it to', async () => {
    const speaker = new FakeSpeaker();
    const playback = new Playback(speaker);

    await playback.unlock();

    expect(speaker.unlocked).toBe(1);
  });

  it('starts playback on the first chunk and keeps the order', async () => {
    const speaker = new FakeSpeaker();
    const playback = new Playback(speaker);

    playback.push(Int16Array.from([1]), 24_000);
    await settle();
    expect(
      speaker.played.map((clip) => clip.pcm),
      'the first clip starts on arrival',
    ).toEqual([[1]]);
    expect(speaker.played[0]?.rate).toBe(24_000);
    expect(playback.started, 'the start is counted for a preview press').toBe(1);

    playback.push(Int16Array.from([2]), 24_000);
    await settle();
    expect(speaker.played.length, 'the second clip waits for the first to end').toBe(1);

    speaker.finish();
    await settle();
    expect(speaker.played.map((clip) => clip.pcm)).toEqual([[1], [2]]);
    expect(playback.playing).toBe(true);

    speaker.finish();
    await settle();
    expect(playback.playing).toBe(false);
  });

  it('drops the queue when the socket reconnects', async () => {
    const speaker = new FakeSpeaker();
    const playback = new Playback(speaker);
    playback.push(Int16Array.from([1]), 24_000);
    playback.push(Int16Array.from([2]), 24_000);
    await settle();

    playback.drop();
    speaker.finish();
    await settle();
    expect(
      speaker.played.map((clip) => clip.pcm),
      'the queued clip never sounds',
    ).toEqual([[1]]);
    expect(playback.playing).toBe(false);
  });

  it('stops the sounding clip when a drop is followed by a push', async () => {
    const speaker = new FakeSpeaker();
    const playback = new Playback(speaker);
    playback.push(Int16Array.from([1]), 24_000);
    await settle();
    expect(speaker.played.map((clip) => clip.pcm)).toEqual([[1]]);

    // The socket drops while the first clip is still sounding, then the
    // reconnected socket delivers a new one. The old clip is stopped, so the
    // new one never sounds on top of it.
    playback.drop();
    playback.push(Int16Array.from([2]), 24_000);
    await settle();
    expect(speaker.stopped, 'the sounding clip is stopped').toBe(1);
    expect(speaker.played.map((clip) => clip.pcm)).toEqual([[1], [2]]);

    speaker.finish();
    await settle();
    expect(playback.playing).toBe(false);
  });

  it('plays nothing for a clip that carries no samples', async () => {
    const speaker = new FakeSpeaker();
    const playback = new Playback(speaker);
    playback.push(Int16Array.from([]), 24_000);
    await settle();
    expect(speaker.played).toEqual([]);
    expect(playback.playing).toBe(false);
  });
});
