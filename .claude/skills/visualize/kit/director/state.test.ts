import assert from "node:assert/strict";
import { test } from "node:test";

import type { ClipManifest } from "../model/records.ts";
import type {
  Explanation,
  Params,
  SceneController,
  SceneModule,
  Sim,
  Story,
} from "../model/types.ts";
import {
  continueOutcome,
  createDirectorState,
  hashStepNumber,
  needsSettle,
  reduce,
  sceneDelta,
  stepIndexFromHash,
  type DirectorAction,
  type DirectorState,
} from "./state.ts";

function value(sim: Sim, key: string): number {
  const fact = sim[key];
  return fact === undefined ? Number.NaN : fact.value;
}

function stubScene(primitive: string): SceneModule {
  return {
    PRIMITIVES: [primitive],
    mount(): SceneController {
      return {
        setFocus() {},
        setReveal() {},
        setCamera() {},
        resetCamera() {},
        setTheme() {},
        resize() {},
        getCalloutPos() {
          return null;
        },
        update() {},
        dispose() {},
        drawn() {
          return 0;
        },
      };
    },
  };
}

const STORY: Story = {
  title: "Director state",
  about: "A small story for the director reducer.",
  sceneId: "director-state",
  modes: ["2d", "3d"],
  variants: [
    { name: "quick", label: "Quick", defaults: { calls: 2 } },
    { name: "slow", label: "Slow", defaults: { calls: 5 } },
  ],
  controls: [{ id: "calls", label: "Calls", min: 0, max: 8, step: 1 }],
  telemetry: [
    {
      id: "frames",
      label: "frames",
      format: (sim: Sim) => `${value(sim, "frames")} frames`,
    },
    {
      id: "calls",
      label: "calls",
      format: (sim: Sim) => `${value(sim, "calls")} calls`,
    },
  ],
  steps: [
    {
      step: 1,
      tab: null,
      title: "First",
      narration: "The [composer|composer] sends {frames}.",
      focus: ["frame"],
      camera: { preset: "hero" },
      callouts: [],
    },
    {
      step: 2,
      tab: null,
      title: "Second",
      narration: "The result returns after {calls} calls.",
      focus: ["result"],
      camera: { preset: "front" },
      callouts: [],
      tryOut: {
        prompt: "Reach 8 frames",
        check: (sim: Sim) => value(sim, "frames") >= 8,
        success: "You made {frames}.",
        reachable: [{ calls: 6 }],
      },
    },
  ],
  claims: [],
  coverage: {
    source: "director test",
    topics: [{ topic: "frames", where: "step:1" }],
  },
  sources: [],
  illustrative: [],
  allow: [],
};

function model(params: Params, _variant: string, t = 0): Sim {
  const calls = params["calls"] ?? 0;
  return {
    calls: { value: calls, unit: "calls" },
    frames: { value: calls + 2, unit: "frames" },
    phase: { value: t, unit: "s" },
  };
}

const EXPLANATION: Explanation = {
  simModel: model,
  story: STORY,
  scenes: { "2d": stubScene("strip"), "3d": stubScene("nodeBlock") },
};

function clip(step: number): ClipManifest["variants"][string][number] {
  return {
    step,
    textSha256: "test",
    durationMs: 10_000,
    type: "audio/wav",
    audio: "",
  };
}

const CLIPS: ClipManifest = {
  voice: "test",
  model: "test",
  variants: {
    quick: [clip(1), clip(2)],
    slow: [clip(1), clip(2)],
  },
};

function initial(options: Parameters<typeof createDirectorState>[2] = {}): DirectorState {
  return createDirectorState(EXPLANATION, CLIPS, options);
}

function apply(state: DirectorState, action: DirectorAction): DirectorState {
  return reduce(EXPLANATION, CLIPS, state, action);
}

test("the initial state resolves the first step for the first variant", () => {
  const state = initial();
  assert.equal(state.step, 0);
  assert.equal(state.variant, "quick");
  assert.equal(state.theme, "light");
  assert.equal(state.mode, "2d");
  assert.equal(state.playing, false);
  assert.equal(state.playhead, 0);
  assert.equal(state.duration, 10);
  assert.equal(state.params["calls"], 2);
  assert.equal(value(state.sim, "frames"), 4);
  assert.equal(state.telemetry[0]?.value, "4 frames");
  assert.equal(state.telemetry[1]?.value, "2 calls");
  assert.equal(state.resolved.texts.title, "First");
  assert.equal(state.resolved.texts.narration, "The composer sends 4 frames.");
  assert.equal(state.captionsOpen, true);
});

test("step navigation clamps and resets the playhead", () => {
  let state = initial();
  state = apply(state, { type: "seekStep", step: 1 });
  assert.equal(state.step, 1);
  assert.equal(state.resolved.texts.title, "Second");
  assert.equal(state.playing, false);
  assert.equal(state.playhead, 0);

  assert.equal(apply(state, { type: "seekStep", step: -4 }).step, 0);
  assert.equal(apply(state, { type: "seekStep", step: 99 }).step, 1);
});

test("a variant switch keeps the step and recomputes the params and telemetry", () => {
  let state = initial();
  state = apply(state, { type: "seekTime", seconds: 3 });
  state = apply(state, { type: "setVariant", variant: "slow" });
  assert.equal(state.variant, "slow");
  assert.equal(state.step, 0);
  assert.equal(state.playhead, 3);
  assert.equal(state.params["calls"], 5);
  assert.equal(value(state.sim, "frames"), 7);
  assert.equal(state.telemetry[0]?.value, "7 frames");
  assert.equal(state.telemetry[1]?.value, "5 calls");
});

test("a theme switch preserves step, variant and playhead", () => {
  let state = initial();
  state = apply(state, { type: "seekStep", step: 1 });
  state = apply(state, { type: "setVariant", variant: "slow" });
  state = apply(state, { type: "seekTime", seconds: 4 });
  const dark = apply(state, { type: "setTheme", theme: "dark" });
  assert.equal(dark.theme, "dark");
  assert.equal(dark.step, 1);
  assert.equal(dark.variant, "slow");
  assert.equal(dark.playhead, 4);
});

test("a mode switch preserves step, variant, theme and playhead", () => {
  let state = initial();
  state = apply(state, { type: "seekStep", step: 1 });
  state = apply(state, { type: "setVariant", variant: "slow" });
  state = apply(state, { type: "setTheme", theme: "dark" });
  state = apply(state, { type: "seekTime", seconds: 4 });
  const three = apply(state, { type: "setMode", mode: "3d" });
  assert.equal(three.mode, "3d");
  assert.equal(three.step, 1);
  assert.equal(three.variant, "slow");
  assert.equal(three.theme, "dark");
  assert.equal(three.playhead, 4);
  assert.equal(three.duration, 10);
});

test("setSim recomputes the model and the live telemetry", () => {
  let state = initial();
  state = apply(state, { type: "seekTime", seconds: 2 });
  const tuned = apply(state, { type: "setSim", patch: { calls: 7 } });
  assert.equal(tuned.params["calls"], 7);
  assert.equal(value(tuned.sim, "frames"), 9);
  assert.equal(value(tuned.sim, "phase"), 2);
  assert.equal(tuned.telemetry[0]?.value, "9 frames");
  assert.equal(tuned.telemetry[1]?.value, "7 calls");
  assert.equal(tuned.playhead, 2);
});

test("the challenge card pauses playback and verifies through the bundled check", () => {
  let state = initial();
  state = apply(state, { type: "seekStep", step: 1 });
  assert.equal(state.challengeVisible, true);
  assert.equal(state.challengeVerified, false);
  assert.equal(state.playing, false);

  state = apply(state, { type: "setPlaying", playing: true });
  assert.equal(state.playing, true);
  state = apply(state, { type: "setSim", patch: { calls: 0 } });
  assert.equal(state.challengeVerified, false);
  state = apply(state, { type: "tick", dt: 20 });
  assert.equal(state.playing, false);
  assert.equal(state.playhead, 10);
  assert.equal(state.step, 1);

  state = apply(state, { type: "setSim", patch: { calls: 6 } });
  assert.equal(value(state.sim, "frames"), 8);
  assert.equal(state.challengeVerified, true);
  assert.ok(state.verified.includes(2));
});

test("playback advances the playhead and stops at a challenge step", () => {
  let state = initial();
  state = apply(state, { type: "setPlaying", playing: true });
  state = apply(state, { type: "tick", dt: 4 });
  assert.equal(state.playing, true);
  assert.equal(state.playhead, 4);
  assert.equal(value(state.sim, "phase"), 4);

  state = apply(state, { type: "tick", dt: 7 });
  assert.equal(state.step, 1);
  assert.equal(state.playing, false);
  assert.equal(state.playhead, 0);
});

test("a step opens at its at phase and animates from there", () => {
  const first = STORY.steps[0];
  const second = STORY.steps[1];
  assert.ok(first !== undefined && second !== undefined);
  const explanation: Explanation = {
    ...EXPLANATION,
    story: { ...STORY, steps: [{ ...first, at: 2 }, second] },
  };
  const state = createDirectorState(explanation, CLIPS);
  assert.equal(value(state.sim, "phase"), 2, "the live sim opens at the step's at");

  const later = reduce(explanation, CLIPS, state, { type: "seekTime", seconds: 1 });
  assert.equal(value(later.sim, "phase"), 3, "the live sim advances from at with the playhead");

  // The resolved texts are the build's evaluation, which is at `at` alone.
  assert.equal(value(state.resolved.sim, "phase"), 2);
});

test("the voice link focuses its part while the playhead is inside the window", () => {
  let state = initial();
  state = apply(state, { type: "seekTime", seconds: 2 });
  assert.equal(state.voicePart, "composer");
  assert.deepEqual(state.focus, ["composer"]);

  state = apply(state, { type: "seekTime", seconds: 0 });
  assert.equal(state.voicePart, null);
  assert.deepEqual(state.focus, ["frame"]);
});

test("reduced motion advances the transport while the scene is held still", () => {
  let state = initial({ reducedMotion: true });
  state = apply(state, { type: "setPlaying", playing: true });
  state = apply(state, { type: "tick", dt: 5 });
  // The narration keeps playing, so the playhead follows it; the reducer's
  // t is the playhead, and the scene is what gets the zero step.
  assert.equal(state.playhead, 5);
  assert.equal(value(state.sim, "phase"), 5);
  assert.equal(sceneDelta(state, 1 / 60), 0);

  state = apply(state, { type: "tick", dt: 5 });
  assert.equal(state.step, 1);
  assert.equal(state.playing, false);
  assert.equal(state.playhead, 0);

  let moving = initial();
  assert.equal(sceneDelta(moving, 1 / 60), 1 / 60);
  moving = apply(moving, { type: "setReducedMotion", reduced: true });
  assert.equal(sceneDelta(moving, 1 / 60), 0);
});

test("a reduced-motion state change owes the scene one settle pass", () => {
  const state = initial({ reducedMotion: true });
  assert.equal(needsSettle(null, state), true);
  assert.equal(sceneDelta(state, 1 / 60), 0);

  // A step change is the case the ease cannot carry under a zero delta: the
  // shell settles the new step's camera, reveal and focus at the change.
  const next = apply(state, { type: "seekStep", step: 1 });
  assert.equal(needsSettle(state, next), true);
  assert.equal(sceneDelta(next, 1 / 60), 0);

  // A playhead tick moves no drawing target, so it owes no render pass; a
  // seek that crosses a voice window moves the focus, so it does.
  const played = apply(state, { type: "setPlaying", playing: true });
  const ticked = apply(played, { type: "tick", dt: 0.5 });
  assert.equal(needsSettle(played, ticked), false);
  const intoWindow = apply(state, { type: "seekTime", seconds: 2 });
  assert.equal(needsSettle(state, intoWindow), true, "a seek into the voice window moves the focus");

  const theme = apply(state, { type: "setTheme", theme: "dark" });
  assert.equal(needsSettle(state, theme), true);

  const moving = initial();
  assert.equal(needsSettle(null, moving), false);
  assert.equal(sceneDelta(moving, 1 / 60), 1 / 60);

  const turned = apply(moving, { type: "setReducedMotion", reduced: true });
  assert.equal(needsSettle(moving, turned), true);
});

test("the transport advances a step at the clip end and stops on the last", () => {
  let state = initial();
  state = apply(state, { type: "setPlaying", playing: true });
  state = apply(state, { type: "tick", dt: 9.5 });
  assert.equal(state.step, 0);
  assert.equal(state.playing, true);
  state = apply(state, { type: "tick", dt: 0.6 });
  assert.equal(state.step, 1);
  assert.equal(state.playhead, 0);
  assert.equal(state.playing, false);

  state = apply(state, { type: "setSim", patch: { calls: 6 } });
  assert.equal(state.challengeVerified, true);
  state = apply(state, { type: "setPlaying", playing: true });
  state = apply(state, { type: "tick", dt: 10.1 });
  assert.equal(state.step, 1);
  assert.equal(state.playing, false);
  assert.equal(state.playhead, 10);
});

test("the challenge badge follows the live inputs, not the first success", () => {
  let state = initial();
  state = apply(state, { type: "seekStep", step: 1 });
  state = apply(state, { type: "setSim", patch: { calls: 6 } });
  assert.equal(value(state.sim, "frames"), 8);
  assert.equal(state.challengeVerified, true);
  assert.ok(state.verified.includes(2));

  state = apply(state, { type: "setSim", patch: { calls: 0 } });
  assert.equal(value(state.sim, "frames"), 2);
  assert.equal(state.challengeVerified, false);
  // The step stays passable: the latch records that it was verified once.
  assert.ok(state.verified.includes(2));

  state = apply(state, { type: "setSim", patch: { calls: 6 } });
  assert.equal(state.challengeVerified, true);
});

test("deep links carry the 1-based step number the pills show", () => {
  assert.equal(hashStepNumber(0), 1);
  assert.equal(hashStepNumber(4), 5);
  assert.equal(stepIndexFromHash(1), 0);
  assert.equal(stepIndexFromHash(5), 4);
  assert.equal(initial({ step: stepIndexFromHash(2) }).step, 1);
});

test("continue moves focus to the next pill and finish to the card's own pill", () => {
  assert.deepEqual(continueOutcome(0, 3), { action: "next", focusStep: 1 });
  assert.deepEqual(continueOutcome(2, 3), { action: "next", focusStep: 3 });
  assert.deepEqual(continueOutcome(3, 3), { action: "dismiss", focusStep: 3 });
  assert.deepEqual(continueOutcome(0, 0), { action: "dismiss", focusStep: 0 });
});

test("a throwing model and formatter are recorded without crashing the reducer", () => {
  const brokenStory: Story = {
    ...STORY,
    telemetry: [
      {
        id: "frames",
        label: "frames",
        format: () => {
          throw new Error("formatter down");
        },
      },
    ],
  };
  const broken: Explanation = {
    simModel: () => {
      throw new Error("model down");
    },
    story: brokenStory,
    scenes: EXPLANATION.scenes,
  };
  const state = createDirectorState(broken, CLIPS);
  assert.ok(state.issues.some((issue) => issue.kind === "model"));
  assert.ok(state.issues.some((issue) => issue.kind === "telemetry"));
  assert.equal(state.telemetry[0]?.value, "");
  assert.equal(state.telemetry[0]?.label, "frames");
});
