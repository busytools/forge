import type { Fact, Params, Sim } from "../../kit/model/types.ts";

/**
 * The capture chain as a small model: 16 kHz sampling at 16 bits, two bytes
 * per sample, and 20 ms energy frames. The only input is the length of the
 * sound in seconds; a word and a sentence are the two variants.
 */

const SAMPLE_RATE_HZ = 16000;
const BIT_DEPTH = 16;
const BYTES_PER_SAMPLE = BIT_DEPTH / 8;
const FRAME_MS = 20;
const FRAMES_PER_SECOND = 1000 / FRAME_MS;
const TARGET_FRAMES = 120;
const MIN_SECONDS = 0.1;
const MAX_SECONDS = 4;

function secondsOf(params: Params): number {
  const raw = params["seconds"];
  if (raw === undefined || !Number.isFinite(raw)) return 0.5;
  return Math.max(MIN_SECONDS, Math.min(MAX_SECONDS, raw));
}

function factOf(value: number, unit: Fact["unit"]): Fact {
  return { value, unit };
}

export function simModel(params: Params, _variant: string, _t?: number): Sim {
  const seconds = secondsOf(params);
  const samples = Math.round(SAMPLE_RATE_HZ * seconds);
  const bytes = samples * BYTES_PER_SAMPLE;
  const frames = Math.round(seconds * FRAMES_PER_SECOND);
  return {
    seconds: factOf(seconds, "s"),
    sampleRate: factOf(SAMPLE_RATE_HZ, "Hz"),
    bitDepth: factOf(BIT_DEPTH, "bits"),
    bytesPerSample: factOf(BYTES_PER_SAMPLE, "bytes"),
    samples: factOf(samples, "samples"),
    bytes: factOf(bytes, "bytes"),
    frameMs: factOf(FRAME_MS, "ms"),
    framesPerSecond: factOf(FRAMES_PER_SECOND, "frames/s"),
    frames: factOf(frames, "frames"),
    nyquist: factOf(SAMPLE_RATE_HZ / 2, "Hz"),
    target: factOf(TARGET_FRAMES, "frames"),
  };
}
