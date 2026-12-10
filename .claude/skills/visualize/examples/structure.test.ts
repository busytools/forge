import assert from "node:assert/strict";
import { test } from "node:test";

import type { ExplanationSpec } from "../kit/model/types.ts";

/**
 * Both shipped examples are the reference the skill is judged by: a story
 * long enough to earn a step-through (5-7 steps), a live telemetry readout,
 * and one try-it-yourself challenge. A shorter story is a slide; a longer
 * one is a lecture.
 */
const EXAMPLES = ["forge-architecture", "microphone"] as const;

for (const name of EXAMPLES) {
  test(`${name}: 5-7 steps, telemetry and a tryOut`, async () => {
    const module = (await import(`./${name}/explanation.ts`)) as { default: ExplanationSpec };
    const story = module.default.story;
    assert.ok(
      story.steps.length >= 5 && story.steps.length <= 7,
      `${name} has ${story.steps.length} steps; the range is 5-7`,
    );
    assert.ok(story.telemetry.length > 0, `${name} has no telemetry`);
    assert.ok(
      story.steps.some((step) => step.tryOut !== undefined),
      `${name} has no tryOut step`,
    );
  });
}
