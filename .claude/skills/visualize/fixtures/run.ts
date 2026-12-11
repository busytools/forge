/**
 * The content fault suite. Generates every fixture into fixtures/.gen/,
 * runs each fault's targeted check, and asserts the named failure it was
 * planted to cause. The clean fixture must pass the content audit and the
 * purity check. Exits 0 only when every fault is caught and the clean
 * fixture passes.
 *
 *   node fixtures/run.ts          the full fault suite
 *   node fixtures/run.ts --clean  write and verify the clean fixture only
 */
import { renderExplanation, purity } from "../kit/model/resolve.ts";
import { runContentAudit } from "../audit/index.ts";
import { FIXTURE_NAMES, makeExplanation, writeFixture, type FixtureName } from "./make.ts";

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function renderProblems(name: FixtureName): string[] {
  try {
    renderExplanation(makeExplanation(name));
    return [];
  } catch (error) {
    return [messageOf(error)];
  }
}

function contentProblems(name: FixtureName): string[] {
  const explanation = makeExplanation(name);
  const rendered = renderExplanation(explanation);
  return runContentAudit(explanation, rendered);
}

interface Fault {
  name: FixtureName;
  expect: RegExp;
  check: () => string[];
}

const faults: Fault[] = [
  { name: "modes-mismatch", expect: /mode "3d"/, check: () => renderProblems("modes-mismatch") },
  { name: "impure-clock", expect: /not pure/, check: () => purity(makeExplanation("impure-clock")) },
  { name: "dangling-slot", expect: /missingPath/, check: () => renderProblems("dangling-slot") },
  { name: "narration-80-vs-55", expect: /"80 ms"/, check: () => contentProblems("narration-80-vs-55") },
  { name: "unit-swap", expect: /"55 m"/, check: () => contentProblems("unit-swap") },
  { name: "bare-number", expect: /"37"/, check: () => contentProblems("bare-number") },
  { name: "claim-on-wrong-step", expect: /^claims:/m, check: () => contentProblems("claim-on-wrong-step") },
  { name: "claim-false-in-variant", expect: /^claims:/m, check: () => contentProblems("claim-false-in-variant") },
  { name: "rounded-shares", expect: /^arithmetic:/m, check: () => contentProblems("rounded-shares") },
  { name: "three-core-topics", expect: /^coverage:/m, check: () => contentProblems("three-core-topics") },
  { name: "silent-deferral", expect: /deferred core topic/, check: () => renderProblems("silent-deferral") },
  { name: "missing-source", expect: /^sources:/m, check: () => contentProblems("missing-source") },
  { name: "always-true-challenge", expect: /^challenge:/m, check: () => contentProblems("always-true-challenge") },
];

function cleanProblems(): string[] {
  const explanation = makeExplanation("clean");
  const rendered = renderExplanation(explanation);
  return [...purity(explanation), ...runContentAudit(explanation, rendered)];
}

const cleanOnly = process.argv.includes("--clean");
for (const name of FIXTURE_NAMES) {
  if (cleanOnly && name !== "clean") continue;
  console.log(`wrote ${writeFixture(name)}`);
}

let failed = false;
const clean = cleanProblems();
if (clean.length > 0) {
  failed = true;
  console.log("clean fixture FAILED:");
  for (const problem of clean) console.log(`  ${problem}`);
} else {
  console.log("clean fixture: passed (audit and purity)");
}

if (!cleanOnly) {
  let missed = 0;
  for (const fault of faults) {
    let problems: string[];
    try {
      problems = fault.check();
    } catch (error) {
      problems = [messageOf(error)];
    }
    const hit = problems.find((problem) => fault.expect.test(problem));
    if (hit === undefined) {
      missed += 1;
      const got = problems.length === 0 ? "no problems" : problems.join(" | ");
      console.log(`MISSED ${fault.name}: expected ${fault.expect}, got ${got}`);
    } else {
      console.log(`caught ${fault.name}: ${hit}`);
    }
  }
  if (missed > 0) {
    failed = true;
    console.log(`${missed} fault${missed === 1 ? "" : "s"} missed`);
  } else {
    console.log(`all ${faults.length} faults caught`);
  }
}

process.exitCode = failed ? 1 : 0;
