import type { ExplanationSpec, Story } from "../../kit/model/types.ts";
import { fact } from "../../kit/model/facts.ts";
import { formatFact } from "../../kit/model/units.ts";
import { simModel } from "./model.ts";

/**
 * How a turn flows through forge: the question, the composer and the socket,
 * the session task and the engine, the tool call and its result, the final
 * assistant and the result frame, then the transcript.
 */

const story: Story = {
  title: "How a turn flows through forge",
  about:
    "One agent turn, from the question to the result frame, across the composer, " +
    "the socket, the session task, the engine, the tools and the transcript.",
  sceneId: "forge-architecture",
  modes: ["2d", "3d"],
  variants: [
    { name: "quick", label: "A quick answer", defaults: { toolCalls: 0 } },
    { name: "tool-heavy", label: "A tool-heavy turn", defaults: { toolCalls: 3 } },
  ],
  controls: [{ id: "toolCalls", label: "Tool calls", min: 0, max: 5, step: 1 }],
  telemetry: [
    {
      id: "frames",
      label: "frames",
      format: (sim) => formatFact(fact(sim, "frames"), "unit"),
    },
    {
      id: "calls",
      label: "tool calls",
      format: (sim) => formatFact(fact(sim, "toolCalls"), "unit"),
    },
    {
      id: "roundTrips",
      label: "round trips",
      format: (sim) => formatFact(fact(sim, "roundTrips"), "unit"),
    },
    {
      id: "toolFrames",
      label: "tool frames",
      format: (sim) => formatFact(fact(sim, "toolFrames"), "unit"),
    },
  ],
  steps: [
    {
      step: 1,
      tab: "Question",
      title: "The question",
      narration:
        "A question is typed into the page. The page turns it into a user frame and the turn begins. " +
        "Nothing has reached the engine yet.",
      focus: ["composer"],
      camera: { preset: "composer" },
      callouts: [{ target: "composer", label: "the question", place: "bottom" }],
    },
    {
      step: 2,
      tab: "Composer",
      title: "The composer and the socket",
      narration:
        "[The composer hands the question to the socket|composer]. The socket carries the question to the server " +
        "and carries every answer back. The frame stream starts here.",
      focus: ["composer", "socket"],
      camera: { preset: "composer" },
      callouts: [{ target: "socket", label: "the socket", place: "bottom" }],
    },
    {
      step: 3,
      tab: "Session",
      title: "The session task and the engine",
      narration:
        "The server's session task owns the turn. The session's engine was spawned when the session started; " +
        "the turn sends it the question through the already-bound handle. The engine answers in stream-json " +
        "frames, and each tool call is another model round trip inside the engine.",
      focus: ["session", "engine"],
      camera: { preset: "session" },
      callouts: [{ target: "session", label: "the session task", place: "bottom" }],
    },
    {
      step: 4,
      tab: "Tool frames",
      title: "The assistant frame and the tool frames",
      narration:
        "The engine answers with an assistant frame. When a tool is called, the next assistant frame carries " +
        "the tool_use, and each tool call adds two tool frames and one model round trip inside the engine. " +
        "With {toolCalls:bare} tool calls, that is {toolFrames:bare} tool frames.",
      focus: ["engine", "tools"],
      camera: { preset: "engine", zoom: 1 },
      callouts: [
        { target: "engine", label: "the engine", place: "top" },
        { target: "tools", label: "the tool call", place: "bottom" },
      ],
    },
    {
      step: 5,
      tab: "Tool result",
      title: "The tool result",
      narration:
        "When a tool is called, the engine executes it and emits the tool_result as an inbound user frame. " +
        "The SDK decodes that frame; the session task does not send it. The engine carries on with the next " +
        "model round trip.",
      focus: ["engine", "tools"],
      camera: { preset: "tools" },
      callouts: [{ target: "tools", label: "the tool result", place: "bottom" }],
    },
    {
      step: 6,
      tab: "Result",
      title: "The final assistant and the result frame",
      narration:
        "The final assistant frame closes the turn, and the turn ends on the result frame. " +
        "The frame total is the prompt, the assistant frames, the tool frames and the result: " +
        "{promptFrames:bare} + {textFrames:bare} + {toolFrames:bare} + {resultFrames:bare} = " +
        "{frames:bare} frames.",
      focus: ["frames", "frame_end", "engine"],
      camera: { preset: "frames" },
      callouts: [{ target: "frame_end", label: "the result frame", place: "bottom" }],
    },
    {
      step: 7,
      tab: "Transcript",
      title: "The transcript",
      narration:
        "The session task folds the frames into the conversation record, and the transcript draws the turn: " +
        "the prompt, the assistant frames, the tool calls and the result. The next question waits.",
      focus: ["transcript", "frames", "calls"],
      camera: { preset: "transcript" },
      callouts: [{ target: "transcript", label: "the transcript", place: "top" }],
      tryOut: {
        prompt: "Can you push the turn past {target:bare} frames?",
        check: (sim) => fact(sim, "frames").value > fact(sim, "target").value,
        success: "You reached {frames}.",
        reachable: [{ toolCalls: 4 }],
      },
    },
  ],
  claims: [
    {
      text: "each tool call adds two tool frames and one model round trip",
      step: 4,
      test: (sim) =>
        fact(sim, "toolFrames").value === 2 * fact(sim, "toolCalls").value &&
        fact(sim, "roundTrips").value === fact(sim, "toolCalls").value + 1,
    },
    {
      text: "the turn ends on the result frame",
      step: 6,
      test: (sim) =>
        fact(sim, "resultFrames").value === 1 &&
        fact(sim, "frames").value ===
          fact(sim, "promptFrames").value +
            fact(sim, "textFrames").value +
            fact(sim, "toolFrames").value +
            fact(sim, "resultFrames").value,
    },
    {
      text: "the frame total is the prompt, the assistant frames, the tool frames and the result",
      step: 6,
      test: (sim) =>
        fact(sim, "textFrames").value === 1 + fact(sim, "toolCalls").value &&
        fact(sim, "toolFrames").value === 2 * fact(sim, "toolCalls").value &&
        fact(sim, "frames").value ===
          fact(sim, "promptFrames").value +
            fact(sim, "textFrames").value +
            fact(sim, "toolFrames").value +
            fact(sim, "resultFrames").value,
    },
  ],
  coverage: {
    source: "the 2.1.280 wire baselines and docs/book/src/architecture.md",
    topics: [
      { topic: "composer", core: true, where: "step:2" },
      { topic: "socket", core: true, where: "step:2" },
      { topic: "session task", core: true, where: "step:3" },
      { topic: "engine", core: true, where: "step:3" },
      { topic: "tool call", core: true, where: "step:4" },
      { topic: "tool result", core: true, where: "step:5" },
      { topic: "result frame", core: true, where: "step:6" },
      { topic: "transcript", core: true, where: "step:7" },
    ],
  },
  sources: [
    {
      id: "bash-tool",
      label:
        "crates/forge-test-harness/baselines/sdk/2.1.280/bash_tool.jsonl (one tool call: prompt, init, " +
        "assistant text, tool_use, tool_result, assistant text, result - six conversational frames)",
      value: { value: 6, unit: "frames" },
    },
    {
      id: "backgrounded-bash",
      label:
        "crates/forge-test-harness/baselines/sdk/2.1.280/backgrounded_bash_lifecycle.jsonl (three tool calls: " +
        "prompt, init, three assistant frames, three tool_uses, three tool_results, final assistant, result - " +
        "twelve conversational frames)",
      value: { value: 12, unit: "frames" },
    },
    {
      id: "architecture",
      label:
        "docs/book/src/architecture.md (the session task, the engine behind it, and the view contract the " +
        "transcript reads)",
    },
  ],
  illustrative: [],
  allow: [],
};

const explanation: ExplanationSpec = { simModel, story };
export default explanation;
