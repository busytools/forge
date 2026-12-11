/**
 * The examples' pre-merge gate.
 *
 *   node examples/gate.ts               every shipped example
 *   node examples/gate.ts <root>...     named roots
 *
 * `npm test` and `npm run faults` never touch the examples: their voice.json,
 * shots and built pages are gitignored local artifacts, so the unit suite has
 * nothing to run the gate against a fresh checkout (their evidence.json is
 * committed, but the gate refuses a root with no voice clips or no shots).
 * That leaves a stale evidence record and a stale review record invisible
 * until someone opens the page by hand. This script is the hand-over's step:
 * it refuses an example with no voice clips or no shots, then runs
 * build/gate.ts's checks for every root that has both, and exits non-zero on
 * the first named problem.
 */
import { existsSync, readdirSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

import { runGate } from "../build/gate.ts";

/**
 * Every example root: a directory under `examples/` that carries a
 * `scene-manifest.ts`, which is what makes it a buildable lesson. Derived
 * rather than listed, so an author who adds an example cannot have the gate
 * quietly skip it.
 */
export function exampleRoots(skillRoot: string): string[] {
  const dir = join(skillRoot, "examples");
  return readdirSync(dir, { withFileTypes: true })
    .filter(
      (entry) => entry.isDirectory() && existsSync(join(dir, entry.name, "scene-manifest.ts")),
    )
    .map((entry) => `examples/${entry.name}`)
    .sort();
}

export const EXAMPLE_ROOTS: readonly string[] = exampleRoots(resolve(import.meta.dirname, ".."));

function shotCount(root: string): number {
  const dir = join(root, "shots");
  if (!existsSync(dir)) return 0;
  return readdirSync(dir).filter((file) => file.endsWith(".png")).length;
}

export interface ExamplesGateResult {
  problems: string[];
  passed: string[];
}

/**
 * Check every root's prerequisites, then run the gate for each root that has
 * its voice clips and shots. A root missing either is a named problem rather
 * than a silent skip: the artifacts being absent is the state this catches.
 */
export async function runExamplesGate(
  skillRoot: string,
  roots: readonly string[] = EXAMPLE_ROOTS,
): Promise<ExamplesGateResult> {
  const problems: string[] = [];
  const passed: string[] = [];
  for (const rootArg of roots) {
    const rootAbs = resolve(skillRoot, rootArg);
    let ready = true;
    if (!existsSync(join(rootAbs, "voice.json"))) {
      problems.push(`${rootArg}: no voice.json; run node voice/voice.ts ${rootArg}`);
      ready = false;
    }
    if (shotCount(rootAbs) === 0) {
      problems.push(`${rootArg}: no shots; run node check/check.ts ${rootArg}`);
      ready = false;
    }
    if (!ready) continue;
    try {
      const result = await runGate(skillRoot, rootArg);
      if (result.problems.length === 0) {
        passed.push(rootArg);
      } else {
        for (const problem of result.problems) problems.push(`${rootArg}: ${problem}`);
      }
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      problems.push(`${rootArg}: the gate threw: ${reason}`);
    }
  }
  return { problems, passed };
}

async function main(): Promise<void> {
  const skillRoot = resolve(import.meta.dirname, "..");
  const roots = process.argv.slice(2);
  const result = await runExamplesGate(skillRoot, roots.length > 0 ? roots : EXAMPLE_ROOTS);
  for (const root of result.passed) console.log(`examples gate: ${root} PASS`);
  for (const problem of result.problems) console.log(problem);
  if (result.problems.length > 0) {
    console.log(`examples gate: FAIL (${result.problems.length} problems)`);
    process.exitCode = 1;
    return;
  }
  console.log(`examples gate: PASS (${result.passed.length} examples)`);
}

if (process.argv[1] !== undefined && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((error: unknown) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
