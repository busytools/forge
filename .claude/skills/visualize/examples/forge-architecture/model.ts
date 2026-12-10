import type { Fact, Params, Sim } from "../../kit/model/types.ts";

/**
 * One agent turn through forge, as a small model.
 *
 * A turn is one outbound user prompt, one inbound init, one assistant frame
 * per model round trip, two tool frames (tool_use and tool_result) per tool
 * call, and one inbound result. The conversational frames a reader counts are
 * the prompt, the assistant frames, the tool frames and the result; the init
 * frame is the session's opening frame and is counted apart. The engine runs
 * the tool loop itself, so each tool call adds one more model round trip.
 */

const MAX_CALLS = 5;
const PROMPT_FRAMES = 1;
const RESULT_FRAMES = 1;
const TOOL_FRAMES_PER_CALL = 2;
const CHALLENGE_TARGET = 12;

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
  const roundTrips = toolCalls + 1;
  const textFrames = roundTrips;
  const toolFrames = TOOL_FRAMES_PER_CALL * toolCalls;
  const frames = PROMPT_FRAMES + textFrames + toolFrames + RESULT_FRAMES;
  return {
    toolCalls: { value: toolCalls, unit: "calls" },
    promptFrames: frame(PROMPT_FRAMES),
    textFrames: frame(textFrames),
    toolFrames: frame(toolFrames),
    resultFrames: frame(RESULT_FRAMES),
    frames: frame(frames),
    roundTrips: { value: roundTrips, unit: "count" },
    target: frame(CHALLENGE_TARGET),
  };
}
