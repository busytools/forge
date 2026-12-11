import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, readdirSync, rmSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import type { ExplanationSpec } from "../kit/model/types.ts";
import { EXAMPLE_ROOTS, runExamplesGate } from "./gate.ts";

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
 * The examples' evidence is committed; the voice clips, shots and built pages
 * (`voice.json`, `shots/`, `dist/`) are gitignored local artifacts, so the
 * unit suite cannot run their gate against a fresh checkout. What it can hold
 * is the wiring: the hand-over's `npm run examples-gate` exists and runs the
 * same gate every example must pass before a merge.
 */
test("the examples gate is wired as an npm script", () => {
  const root = join(import.meta.dirname, "..");
  const pkg = JSON.parse(readFileSync(join(root, "package.json"), "utf8")) as {
    scripts?: Record<string, string>;
  };
  assert.equal(pkg.scripts?.["examples-gate"], "node examples/gate.ts");
  assert.ok(existsSync(join(root, "examples", "gate.ts")));
});

test("the examples gate covers every example directory", () => {
  const dir = import.meta.dirname;
  const expected = readdirSync(dir, { withFileTypes: true })
    .filter((entry) => entry.isDirectory() && existsSync(join(dir, entry.name, "scene-manifest.ts")))
    .map((entry) => `examples/${entry.name}`)
    .sort();
  assert.deepEqual([...EXAMPLE_ROOTS], expected, "the gate's roots are the example directories");
  assert.ok(expected.includes("examples/forge-architecture") && expected.includes("examples/microphone"));
});

test("the examples gate refuses a root with no voice or shots, naming each", async () => {
  const root = mkdtempSync(join(tmpdir(), "viz-examples-gate-"));
  try {
    mkdirSync(join(root, "lesson"), { recursive: true });
    const result = await runExamplesGate(root, ["lesson"]);
    assert.deepEqual(result.passed, []);
    const problems = result.problems.join("\n");
    assert.match(problems, /lesson: no voice\.json/);
    assert.match(problems, /lesson: no shots/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});
