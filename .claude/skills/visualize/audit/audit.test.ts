import { test } from "node:test";
import assert from "node:assert/strict";
import { renderExplanation } from "../kit/model/resolve.ts";
import { makeExplanation, type FixtureName } from "../fixtures/make.ts";
import { checkArithmetic } from "./arithmetic.ts";
import { checkChallenge } from "./challenge.ts";
import { checkCoverage } from "./coverage.ts";
import { numbersIn } from "./numbers.ts";
import { checkSources } from "./sources.ts";
import { runContentAudit } from "./index.ts";

function audit(name: FixtureName): string[] {
  const explanation = makeExplanation(name);
  const rendered = renderExplanation(explanation);
  return runContentAudit(explanation, rendered);
}

function only(problems: string[], prefix: string): string[] {
  return problems.filter((problem) => problem.startsWith(prefix));
}

test("numbers: digits, thousands, decimals, words, tenths, hedges and units are read", () => {
  const found = numbersIn(
    "One click pulls 2.67 mm; about seventy-five mm; 1,200 bits; four tenths of a millimetre; k10 is a name",
  );
  assert.deepEqual(
    found.map((entry) => entry.value).sort((a, b) => a - b),
    [0.4, 2.67, 75, 1200],
  );
  const approximate = found.find((entry) => entry.value === 75);
  assert.ok(approximate !== undefined);
  assert.equal(approximate.hedge, "approx");
  assert.equal(approximate.unit, "mm");
  const decimals = found.find((entry) => entry.value === 2.67);
  assert.ok(decimals !== undefined);
  assert.equal(decimals.unit, "mm");
  assert.equal(decimals.step, 0.01);
});

test("numbers: a ratio keeps its 1, a range is two numbers, a sign is read", () => {
  const ratio = numbersIn("an 8:1 ratio");
  assert.equal(ratio.length, 1);
  assert.equal(ratio[0]?.value, 8);
  assert.equal(ratio[0]?.unit, ":1");

  const range = numbersIn("an 11-34 cassette");
  assert.deepEqual(range.map((entry) => entry.value), [11, 34]);

  const signed = numbersIn("a -0.8 torque");
  assert.equal(signed[0]?.value, -0.8);

  assert.deepEqual(numbersIn("29 mod 8 = 5").map((entry) => entry.value), [29, 8, 5]);
  assert.deepEqual(numbersIn("55ms, 3x, 40%").map((entry) => entry.unit), ["ms", "x", "%"]);
});

test("numbers: the clean fixture has no number problems and the planted 80 fails", () => {
  assert.deepEqual(only(audit("clean"), "numbers:"), []);
  const problems = only(audit("narration-80-vs-55"), "numbers:");
  assert.ok(problems.some((problem) => problem.includes('"80 ms"')), problems.join("\n"));
  assert.ok(problems.some((problem) => problem.includes("allow: 100 calls")));
  assert.ok(problems.some((problem) => problem.includes("sources: 1000 tokens")));
});

test("numbers: a unit swap and a bare number are caught", () => {
  const swap = only(audit("unit-swap"), "numbers:");
  assert.ok(swap.some((problem) => problem.includes('"55 m"')), swap.join("\n"));
  const bare = only(audit("bare-number"), "numbers:");
  assert.ok(bare.some((problem) => problem.includes('"37"')), bare.join("\n"));
});

test("claims: a claim on the wrong step and a claim false in a variant are caught", () => {
  const wrongStep = only(audit("claim-on-wrong-step"), "claims:");
  assert.ok(wrongStep.some((problem) => problem.includes("not on step 2")), wrongStep.join("\n"));
  const falseVariant = only(audit("claim-false-in-variant"), "claims:");
  assert.ok(falseVariant.some((problem) => problem.includes("false for variant quick")), falseVariant.join("\n"));
  assert.deepEqual(only(audit("clean"), "claims:"), []);
});

test("arithmetic: sums, differences, products and quotients that hold pass", () => {
  const cases = [
    "the rest is 29 + 12 − 5 − 10 = 26 mm",
    "One click: 2.67 × 1.4 = 3.74 mm of travel.",
    "3.74 ÷ 1.4 = 2.67 mm of cable",
    "1.0 × 1.4 = 1.40 mm off its cog",
    "2 + 3 × 4 = 14",
    "The half-wrap rule (half of 17 teeth × 12.7 mm = 108 mm)",
    "16 × 30 × 60 = 28,800 vph",
    "1,200 + 800 = 2,000",
  ];
  for (const text of cases) {
    const result = checkArithmetic([{ where: "t", text }]);
    assert.deepEqual(result.problems, [], text);
    assert.ok(result.checked >= 1, `checked nothing in "${text}"`);
  }
});

test("arithmetic: a wrong sum, product and quotient fail", () => {
  const sum = checkArithmetic([
    { where: "t", text: "Of the 73 mm, the cage gives up 47 mm and the rest 25 mm: 47 + 25 = 73 mm." },
  ]);
  assert.equal(sum.problems.length, 1);
  assert.match(sum.problems[0] ?? "", /"47 \+ 25 = 73 mm" - the left side comes to 72/);
  assert.equal(checkArithmetic([{ where: "t", text: "2.67 × 1.4 = 3.94" }]).problems.length, 1);
  assert.equal(checkArithmetic([{ where: "t", text: "3.74 ÷ 1.4 = 2.91" }]).problems.length, 1);
  assert.deepEqual(checkArithmetic([{ where: "t", text: "3.74 ÷ 1.4 = 2.67" }]).problems, []);
});

test("arithmetic: a hyphen inside a word is not a minus and a range is not a sum", () => {
  const range = `an 11-speed cassette, 11${String.fromCharCode(0x2013)}28`;
  assert.equal(checkArithmetic([{ where: "t", text: range }]).checked, 0);
  assert.equal(checkArithmetic([{ where: "t", text: "29 - 5 = 24" }]).checked, 1);
});

test("arithmetic: a remainder is checked exactly, thousands separators included", () => {
  assert.deepEqual(checkArithmetic([{ where: "t", text: "27 mod 8 = 3: slots 3, 4 and 5 are taken." }]).problems, []);
  assert.match(
    checkArithmetic([{ where: "t", text: "29 mod 8 = 6" }]).problems[0] ?? "",
    /29 mod 8 is 5, not 6/,
  );
  assert.deepEqual(
    checkArithmetic([{ where: "t", text: "h1(cat) = 2,915,253,606, and 2,915,253,606 mod 16 = 6" }]).problems,
    [],
  );
  assert.equal(checkArithmetic([{ where: "t", text: "2,915,253,606 mod 16 = 14" }]).problems.length, 1);
});

test("arithmetic: the clean fixture's shares add up and the planted shares do not", () => {
  assert.deepEqual(only(audit("clean"), "arithmetic:"), []);
  const problems = only(audit("rounded-shares"), "arithmetic:");
  assert.ok(problems.some((problem) => problem.includes("40% + 35% + 25% = 90%")), problems.join("\n"));
});

test("coverage: the source, four core topics, places, deferral and the 75 percent floor", () => {
  assert.deepEqual(only(audit("clean"), "coverage:"), []);
  const few = only(audit("three-core-topics"), "coverage:");
  assert.ok(few.some((problem) => problem.includes("only 3 core topics")), few.join("\n"));

  const deferred = makeExplanation("clean");
  const topic = deferred.story.coverage.topics[1];
  assert.ok(topic !== undefined);
  topic.where = "deferred";
  topic.why = "covered in the deep dive";
  assert.deepEqual(checkCoverage(deferred.story), [], "one deferred of four is exactly 75 percent taught");

  const second = deferred.story.coverage.topics[2];
  assert.ok(second !== undefined);
  second.where = "deferred";
  second.why = "also deferred";
  const problems = checkCoverage(deferred.story);
  assert.ok(problems.some((problem) => problem.includes("only 2 of 4 core topics")), problems.join("\n"));

  const unnamed = makeExplanation("clean");
  unnamed.story.coverage.source = "  ";
  assert.ok(checkCoverage(unnamed.story).some((problem) => problem.includes("name the source")));
});

test("coverage: a deferred core topic needs a why and an about mention", () => {
  const explanation = makeExplanation("clean");
  const topic = explanation.story.coverage.topics[1];
  assert.ok(topic !== undefined);
  topic.where = "deferred";
  explanation.story.about = "A quick look at one turn.";
  const problems = checkCoverage(explanation.story);
  assert.ok(problems.some((problem) => problem.includes("deferred without a reason")), problems.join("\n"));
  assert.ok(problems.some((problem) => problem.includes("about text does not say so")));
});

test("sources: a source value backs an external fact, and removing it fails", () => {
  assert.deepEqual(only(audit("clean"), "sources:"), []);
  const problems = only(audit("missing-source"), "sources:");
  assert.ok(problems.some((problem) => problem.includes('"1000 tokens"')), problems.join("\n"));

  const illustrative = makeExplanation("clean");
  illustrative.story.sources = illustrative.story.sources.filter((source) => source.id !== "wire-budget");
  illustrative.story.illustrative = ["capped at 1000 tokens"];
  assert.deepEqual(checkSources(illustrative, renderExplanation(illustrative)), []);

  const unnamed = makeExplanation("clean");
  const source = unnamed.story.sources[1];
  assert.ok(source !== undefined);
  source.label = "";
  assert.ok(
    checkSources(unnamed, renderExplanation(unnamed)).some((problem) => problem.includes("has no label")),
  );
});

test("challenge: defaults stay unsolved, a reachable set solves it, success numbers hold", () => {
  assert.deepEqual(only(audit("clean"), "challenge:"), []);
  const alwaysTrue = only(audit("always-true-challenge"), "challenge:");
  assert.ok(alwaysTrue.some((problem) => problem.includes("already true at the defaults")), alwaysTrue.join("\n"));

  const none = makeExplanation("clean");
  const step = none.story.steps[1];
  assert.ok(step !== undefined);
  step.tryOut = undefined;
  assert.ok(checkChallenge(none).some((problem) => problem.includes("no try-it challenge")));

  const unreachable = makeExplanation("clean");
  const unreachableStep = unreachable.story.steps[1];
  assert.ok(unreachableStep !== undefined && unreachableStep.tryOut !== undefined);
  unreachableStep.tryOut.reachable = [{ calls: 1 }];
  assert.ok(checkChallenge(unreachable).some((problem) => problem.includes("no reachable set")));

  const badSuccess = makeExplanation("clean");
  const badStep = badSuccess.story.steps[1];
  assert.ok(badStep !== undefined && badStep.tryOut !== undefined);
  badStep.tryOut.success = "You made {frames} in 37 steps.";
  assert.ok(checkChallenge(badSuccess).some((problem) => problem.includes('"37"')));
});

test("runContentAudit: the clean fixture passes every content check", () => {
  assert.deepEqual(audit("clean"), []);
});
