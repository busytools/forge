import type { Fact, Params, Sim } from "../../kit/model/types.ts";

/**
 * One agent turn through forge, as a small model.
 *
 * The engine sends one system init frame, then for every tool call an
 * assistant frame carrying tool_use and a tool_result frame back, then one
 * final assistant frame and one result frame. The session task makes one
 * engine round trip for the question and one more for every tool call.
 */

const MAX_CALLS = 5;
const FRAMES_PER_CALL = 2;
const INIT_FRAMES = 1;
const FINAL_FRAMES = 1;
const RESULT_FRAMES = 1;
const CHALLENGE_TARGET = 11;

function callsOf(params: Params): number {
  const raw = params["toolCalls"];
  if (raw === undefined || !Number.isFinite(raw)) return 0;
  return Math.max(0, Math.min(MAX_CALLS, Math.round(raw)));
}

function frame(value: number): Fact {
  return { value, unit: "frames" };
}

export function simModel(params: Params, _variant: string, _t?: number): Sim {
  const toolCalls = callsOf(params);
  const toolFrames = FRAMES_PER_CALL * toolCalls;
  const frames = INIT_FRAMES + toolFrames + FINAL_FRAMES + RESULT_FRAMES;
  const roundTrips = toolCalls + 1;
  return {
    toolCalls: { value: toolCalls, unit: "calls" },
    framesPerCall: frame(FRAMES_PER_CALL),
    initFrames: frame(INIT_FRAMES),
    finalFrames: frame(FINAL_FRAMES),
    resultFrames: frame(RESULT_FRAMES),
    toolFrames: frame(toolFrames),
    frames: frame(frames),
    roundTrips: { value: roundTrips, unit: "count" },
    target: frame(CHALLENGE_TARGET),
  };
}
