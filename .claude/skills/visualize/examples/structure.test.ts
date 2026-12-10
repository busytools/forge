import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";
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

/**
 * The examples' evidence and voice clips are gitignored local artifacts, so
 * the unit suite cannot run their gate against a fresh checkout. What it can
 * hold is the wiring: the hand-over's `npm run examples-gate` exists and runs
 * the same gate every example must pass before a merge.
 */
test("the examples gate is wired as an npm script", () => {
  const root = join(import.meta.dirname, "..");
  const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8")) as {
    scripts?: Record<string, string>;
  };
  assert.equal(pkg.scripts?.["examples-gate"], "node examples/gate.ts");
  assert.ok(existsSync(join(root, "examples", "gate.ts")));
});
