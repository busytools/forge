import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';

/** One buffer the page's fake audio stack was handed to play. */
interface Scheduled {
  at: number;
  buffer: FakeAudioBuffer;
}

class FakeAudioBuffer {
  readonly numberOfChannels: number;
  readonly length: number;
  readonly sampleRate: number;
  private readonly planes: Float32Array[];

  constructor(options: { numberOfChannels: number; length: number; sampleRate: number }) {
    this.numberOfChannels = options.numberOfChannels;
    this.length = options.length;
    this.sampleRate = options.sampleRate;
    this.planes = Array.from(
      { length: options.numberOfChannels },
      () => new Float32Array(options.length),
    );
  }

  getChannelData(channel: number): Float32Array {
    return this.planes[channel] ?? new Float32Array(0);
  }

  get duration(): number {
    return this.length / this.sampleRate;
  }
}

class FakeAudioContext {
  static made: FakeAudioContext[] = [];
  currentTime = 0;
  destination = {};
  resumed = 0;
  readonly started: Scheduled[] = [];

  constructor() {
    FakeAudioContext.made.push(this);
  }

  resume(): Promise<void> {
    this.resumed += 1;
    return Promise.resolve();
  }

  createBufferSource(): {
    buffer: FakeAudioBuffer | null;
    connect: (destination: unknown) => void;
    start: (at: number) => void;
  } {
    const source: {
      buffer: FakeAudioBuffer | null;
      connect: (destination: unknown) => void;
      start: (at: number) => void;
    } = {
      buffer: null,
      connect: () => {},
      start: (at) => {
        if (source.buffer !== null) this.started.push({ at, buffer: source.buffer });
      },
    };
    return source;
  }
}

async function load(): Promise<typeof import('./audio')> {
  return await import('./audio');
}

beforeEach(() => {
  vi.resetModules();
  FakeAudioContext.made = [];
  vi.stubGlobal('AudioContext', FakeAudioContext);
  vi.stubGlobal('AudioBuffer', FakeAudioBuffer);
});

afterEach(() => {
  vi.unstubAllGlobals();
});

describe('playSamples', () => {
  it('schedules interleaved i16 samples as planar float channels', async () => {
    const { playSamples } = await load();
    playSamples(new Int16Array([0, 16384, -16384, 32767]), 48000, 2);

    const context = FakeAudioContext.made[0];
    expect(context, 'one context is opened for the page').toBeDefined();
    expect(context?.resumed, 'the context wakes from the gesture').toBe(1);
    expect(context?.started).toHaveLength(1);
    const played = context?.started[0];
    expect(played?.at).toBe(0);
    const buffer = played?.buffer;
    expect(buffer?.numberOfChannels).toBe(2);
    expect(buffer?.length).toBe(2);
    expect(buffer?.sampleRate).toBe(48000);
    expect([...(buffer?.getChannelData(0) ?? [])].map((value) => Number(value.toFixed(4)))).toEqual(
      [0, -0.5],
    );
    expect([...(buffer?.getChannelData(1) ?? [])].map((value) => Number(value.toFixed(4)))).toEqual(
      [0.5, 1],
    );
  });

  it('schedules each packet after the one already playing', async () => {
    const { playSamples } = await load();
    playSamples(new Int16Array([0, 0]), 48000, 1);
    playSamples(new Int16Array([1, 1]), 48000, 1);

    const context = FakeAudioContext.made[0];
    expect(FakeAudioContext.made, 'the context is reused').toHaveLength(1);
    expect(context?.started).toHaveLength(2);
    expect(context?.started[0]?.at).toBe(0);
    expect(context?.started[1]?.at).toBeCloseTo(2 / 48000, 10);
  });

  it('ignores a packet with no channels, no rate or no frames', async () => {
    const { playSamples } = await load();
    playSamples(new Int16Array([1, 2]), 48000, 0);
    playSamples(new Int16Array([1, 2]), 0, 1);
    playSamples(new Int16Array([]), 48000, 1);

    const context = FakeAudioContext.made[0];
    expect(context?.started ?? [], 'nothing is scheduled').toHaveLength(0);
  });
});
