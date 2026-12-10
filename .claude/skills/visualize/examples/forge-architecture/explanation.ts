import type { ExplanationSpec, Story } from "../../kit/model/types.ts";
import { fact } from "../../kit/model/facts.ts";
import { formatFact } from "../../kit/model/units.ts";
import { simModel } from "./model.ts";

/**
 * How a turn flows through forge: the question, the composer and the socket,
 * the session task and the engine, the tool call and its result, the final
 * assistant and the result frame, then the board.
 */

const story: Story = {
  title: "How a turn flows through forge",
  about:
    "One agent turn, from the question to the result frame, across the composer, " +
    "the socket, the session task, the engine, the tools and the board.",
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
      callouts: [{ target: "composer", label: "the question", place: "top" }],
    },
    {
      step: 2,
      tab: "Composer",
      title: "The composer and the socket",
      narration:
        "The composer hands the question to the socket. The socket speaks stream-json to the server " +
        "and carries every answer back. The frame stream starts here.",
      focus: ["composer", "socket"],
      camera: { preset: "composer" },
      callouts: [{ target: "socket", label: "the socket", place: "top" }],
    },
    {
      step: 3,
      tab: "Session",
      title: "The session task and the engine",
      narration:
        "The server's session task owns the turn. It spawns the engine and sends it the question. " +
        "The engine answers in stream-json frames, and every tool call costs another engine round trip.",
      focus: ["session", "engine"],
      camera: { preset: "session" },
      callouts: [{ target: "session", label: "the session task", place: "bottom" }],
    },
    {
      step: 4,
      tab: "Tool use",
      title: "The first assistant frame and the tool use",
      narration:
        "The engine answers with the first assistant frame and a tool_use block. " +
        "Each tool call adds two frames and one engine round trip. " +
        "With {toolCalls:bare} tool calls, that is {toolFrames}.",
      focus: ["engine", "tools"],
      camera: { preset: "engine" },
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
        "The tool result comes back as its own frame. The session task hands that tool_result frame " +
        "to the engine and the next round trip begins.",
      focus: ["tools", "engine"],
      camera: { preset: "tools" },
      callouts: [{ target: "tools", label: "the tool result", place: "bottom" }],
    },
    {
      step: 6,
      tab: "Result",
      title: "The final assistant and the result frame",
      narration:
        "The final assistant frame closes the loop, and the turn ends on the result frame. " +
        "The frame count is {initFrames:bare} + {framesPerCall:bare} × {toolCalls:bare} + " +
        "{finalFrames:bare} + {resultFrames:bare} = {frames:bare} frames.",
      focus: ["frames", "engine"],
      camera: { preset: "frames" },
      callouts: [{ target: "frames", label: "the result frame", place: "top" }],
    },
    {
      step: 7,
      tab: "Board",
      title: "The board and the summary",
      narration:
        "The board reads the turn's state: the frames, the calls and the result. " +
        "The page draws the turn and the next question waits.",
      focus: ["board", "frames", "calls"],
      camera: { preset: "board" },
      callouts: [{ target: "board", label: "the board", place: "top" }],
      tryOut: {
        prompt: "Can you push the turn past {target:bare} frames?",
        check: (sim) => fact(sim, "frames").value > fact(sim, "target").value,
        success: "You reached {frames}.",
        reachable: [{ toolCalls: 5 }],
      },
    },
  ],
  claims: [
    {
      text: "each tool call adds two frames and one engine round trip",
      step: 4,
      test: (sim) =>
        fact(sim, "toolFrames").value ===
          fact(sim, "framesPerCall").value * fact(sim, "toolCalls").value &&
        fact(sim, "roundTrips").value === fact(sim, "toolCalls").value + 1,
    },
    {
      text: "the turn ends on the result frame",
      step: 6,
      test: (sim) =>
        fact(sim, "resultFrames").value === 1 &&
        fact(sim, "frames").value ===
          fact(sim, "initFrames").value +
            fact(sim, "toolFrames").value +
            fact(sim, "finalFrames").value +
            fact(sim, "resultFrames").value,
    },
  ],
  coverage: {
    source: "forge's architecture notes and the stream-json codec",
    topics: [
      { topic: "composer", core: true, where: "step:2" },
      { topic: "socket", core: true, where: "step:2" },
      { topic: "session task", core: true, where: "step:3" },
      { topic: "engine", core: true, where: "step:3" },
      { topic: "tool call", core: true, where: "step:4" },
      { topic: "tool result", core: true, where: "step:5" },
      { topic: "result frame", core: true, where: "step:6" },
      { topic: "board", core: true, where: "step:7" },
    ],
  },
  sources: [
    { id: "codec", label: "crates/forge-sdk/src/transport/codec.rs (message types)" },
    { id: "architecture", label: "docs/book/src/architecture.md (the session and engine path)" },
  ],
  illustrative: [],
  allow: [
    {
      value: 2,
      unit: "frames",
      why: "the two frames each tool call adds, as the claim states",
    },
    {
      value: 1,
      unit: "count",
      why: "the one engine round trip each tool call adds, as the claim states",
    },
  ],
};

const explanation: ExplanationSpec = { simModel, story };
export default explanation;
