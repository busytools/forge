import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { matchesFact } from "../kit/model/facts.ts";
import type { EvidenceManifest } from "../kit/model/records.ts";
import { renderExplanation } from "../kit/model/resolve.ts";
import { makeExplanation, type FixtureName } from "../fixtures/make.ts";
import { checkArithmetic } from "./arithmetic.ts";
import { checkChallenge } from "./challenge.ts";
import { checkCoverage } from "./coverage.ts";
import { checkNumbers, isIllustrative, numbersIn } from "./numbers.ts";
import { verifyReview } from "./review.ts";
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

test("numbers: a dotted run is a name, not a quantity", () => {
  assert.deepEqual(numbersIn("Claude 2.1.280 ships"), []);
  assert.deepEqual(numbersIn("1.2.3.4"), []);
  const decimal = numbersIn("1.5 ms");
  assert.equal(decimal.length, 1);
  assert.equal(decimal[0]?.value, 1.5);
  assert.equal(decimal[0]?.unit, "ms");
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

test("arithmetic: a signed operand is read at the start and after an operator", () => {
  assert.deepEqual(checkArithmetic([{ where: "t", text: "-2 x 3 = -6" }]).problems, []);
  const wrongProduct = checkArithmetic([{ where: "t", text: "-2 x 3 = 6" }]);
  assert.equal(wrongProduct.checked, 1);
  assert.equal(wrongProduct.problems.length, 1, wrongProduct.problems.join("\n"));
  assert.deepEqual(checkArithmetic([{ where: "t", text: "-5 + 10 = 5" }]).problems, []);

  const afterOperator = checkArithmetic([{ where: "t", text: "2 x -3 = 6" }]);
  assert.equal(afterOperator.checked, 1, "the signed right operand is checked, not skipped");
  assert.equal(afterOperator.problems.length, 1, afterOperator.problems.join("\n"));
  assert.deepEqual(checkArithmetic([{ where: "t", text: "2 x -3 = -6" }]).problems, []);
});

test("arithmetic: a dotted version is a name, not an equation", () => {
  const version = checkArithmetic([{ where: "t", text: "Claude 2.1.280 + 1 = 2.1.281 ships here" }]);
  assert.equal(version.checked, 0, "a dotted run is never entered mid-number");
  assert.deepEqual(version.problems, []);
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

test("arithmetic: operands convert within a family and a mixed-family sum is refused by name", () => {
  const mixed = checkArithmetic([{ where: "t", text: "5 mm + 5 s = 10 mm" }]);
  assert.equal(mixed.checked, 1);
  assert.ok(mixed.problems.some((problem) => /mixes/i.test(problem)), mixed.problems.join("\n"));

  const converted = checkArithmetic([{ where: "t", text: "0.055 m + 45 mm = 100 mm" }]);
  assert.equal(converted.checked, 1);
  assert.deepEqual(converted.problems, [], "0.055 m is 55 mm, and 55 + 45 = 100");

  const refused = checkArithmetic([{ where: "t", text: "1 m + 2 kg = 3 m" }]);
  assert.ok(refused.problems.some((problem) => /mixes/i.test(problem)), refused.problems.join("\n"));
});

test("arithmetic: ascii x and / are operators, and frames and calls are units", () => {
  const product = checkArithmetic([{ where: "t", text: "2 x 3 = 6" }]);
  assert.ok(product.checked > 0, "2 x 3 is checked");
  assert.deepEqual(product.problems, []);

  const quotient = checkArithmetic([{ where: "t", text: "6 / 3 = 2" }]);
  assert.ok(quotient.checked > 0, "6 / 3 is checked");
  assert.deepEqual(quotient.problems, []);

  const frames = checkArithmetic([{ where: "t", text: "50 frames + 10 frames = 60 frames" }]);
  assert.equal(frames.checked, 1);
  assert.deepEqual(frames.problems, []);

  assert.deepEqual(checkArithmetic([{ where: "t", text: "2 × 3 = 6" }]).problems, []);
  assert.deepEqual(checkArithmetic([{ where: "t", text: "6 ÷ 3 = 2" }]).problems, []);
  assert.equal(checkArithmetic([{ where: "t", text: "2.67 x 1.4 = 3.94" }]).problems.length, 1);
});

test("arithmetic: compound units stay whole", () => {
  const speed = checkArithmetic([{ where: "t", text: "343 m/s + 1 m/s = 344 m/s" }]);
  assert.equal(speed.checked, 1);
  assert.deepEqual(speed.problems, []);

  const temperature = checkArithmetic([{ where: "t", text: "20 °C + 5 °C = 25 °C" }]);
  assert.equal(temperature.checked, 1);
  assert.deepEqual(temperature.problems, []);
});

test("arithmetic: samples read whole, seconds stay seconds, and word units keep their prefix", () => {
  const samples = checkArithmetic([{ where: "t", text: "4000 samples + 4000 = 8000 samples" }]);
  assert.equal(samples.checked, 1);
  assert.deepEqual(samples.problems, []);

  const mixed = checkArithmetic([{ where: "t", text: "5 samples + 5 s = 10 s" }]);
  assert.ok(mixed.problems.some((problem) => /mixes samples and s/.test(problem)), mixed.problems.join("\n"));

  const seconds = checkArithmetic([{ where: "t", text: "2 s + 3 s = 5 s" }]);
  assert.equal(seconds.checked, 1);
  assert.deepEqual(seconds.problems, []);

  const milliseconds = checkArithmetic([
    { where: "t", text: "2 milliseconds + 3 milliseconds = 5 milliseconds" },
  ]);
  assert.equal(milliseconds.checked, 1);
  assert.deepEqual(milliseconds.problems, []);

  const millimetres = checkArithmetic([{ where: "t", text: "5 millimetres + 0.5 cm = 10 mm" }]);
  assert.equal(millimetres.checked, 1);
  assert.deepEqual(millimetres.problems, []);

  const swapped = checkArithmetic([
    { where: "t", text: "5 millimetres + 5 seconds = 10 millimetres" },
  ]);
  assert.ok(swapped.problems.some((problem) => /mixes/.test(problem)), swapped.problems.join("\n"));
});

test("arithmetic: a product converts to its result unit and refuses a dimension mismatch", () => {
  const converted = checkArithmetic([{ where: "t", text: "2 km x 3 = 6000 m" }]);
  assert.equal(converted.checked, 1);
  assert.deepEqual(converted.problems, []);

  const mismatch = checkArithmetic([{ where: "t", text: "2 km x 3 = 6000 s" }]);
  assert.equal(mismatch.checked, 1);
  assert.equal(mismatch.problems.length, 1, mismatch.problems.join("\n"));

  const microphone = checkArithmetic([{ where: "t", text: "16000 Hz x 0.5 s = 8000 samples" }]);
  assert.equal(microphone.checked, 1);
  assert.deepEqual(microphone.problems, []);

  const wrongMicrophone = checkArithmetic([{ where: "t", text: "16000 Hz x 0.5 s = 9000 samples" }]);
  assert.equal(wrongMicrophone.problems.length, 1);

  const mixedProductSum = checkArithmetic([{ where: "t", text: "2 x 3 s + 4 mm = 10 s" }]);
  assert.ok(mixedProductSum.problems.some((problem) => /mixes/.test(problem)), mixedProductSum.problems.join("\n"));

  const sameProductSum = checkArithmetic([{ where: "t", text: "2 x 3 s + 4 s = 10 s" }]);
  assert.deepEqual(sameProductSum.problems, []);
});

test("arithmetic: an area or volume result is its own unit, not the base", () => {
  assert.deepEqual(checkArithmetic([{ where: "t", text: "2 m × 3 m = 6 m²" }]).problems, []);
  assert.deepEqual(checkArithmetic([{ where: "t", text: "2 m x 3 m x 4 m = 24 m³" }]).problems, []);
  assert.deepEqual(checkArithmetic([{ where: "t", text: "2 m x 3 m = 6 m^2" }]).problems, []);
  assert.deepEqual(checkArithmetic([{ where: "t", text: "2 km x 3 km = 6 km²" }]).problems, []);

  const base = checkArithmetic([{ where: "t", text: "2 m x 3 m = 6 m" }]);
  assert.ok(base.problems.some((problem) => problem.includes("do not combine to m")), base.problems.join("\n"));
  const cube = checkArithmetic([{ where: "t", text: "2 m x 3 m = 24 m³" }]);
  assert.ok(cube.problems.some((problem) => problem.includes("do not combine")), cube.problems.join("\n"));
});

test("arithmetic: a power sum converts across prefixes and keeps its own family", () => {
  const area = checkArithmetic([{ where: "t", text: "1 m² + 100 cm² = 1.01 m²" }]);
  assert.equal(area.checked, 1);
  assert.deepEqual(area.problems, [], "100 cm² is 0.01 m²");

  const volume = checkArithmetic([{ where: "t", text: "1 m³ + 1000 cm³ = 1.001 m³" }]);
  assert.equal(volume.checked, 1);
  assert.deepEqual(volume.problems, []);

  const same = checkArithmetic([{ where: "t", text: "2 m² + 3 m² = 5 m²" }]);
  assert.equal(same.checked, 1);
  assert.deepEqual(same.problems, []);

  for (const text of ["1 m² + 1 m = 2 m²", "1 m² + 1 m³ = 2 m²"]) {
    const mixed = checkArithmetic([{ where: "t", text }]);
    assert.equal(mixed.checked, 1, text);
    assert.ok(mixed.problems.some((problem) => /mixes/.test(problem)), mixed.problems.join("\n"));
  }
});

test("arithmetic: a negative result is checked and tokens are read", () => {
  const negative = checkArithmetic([{ where: "t", text: "2 + 3 = -1" }]);
  assert.equal(negative.checked, 1);
  assert.equal(negative.problems.length, 1);
  assert.match(negative.problems[0] ?? "", /not -1/);

  const holds = checkArithmetic([{ where: "t", text: "5 − 10 = -5 mm" }]);
  assert.equal(holds.checked, 1);
  assert.deepEqual(holds.problems, []);

  const tokens = checkArithmetic([{ where: "t", text: "1000 tokens x 2 = 2000 tokens" }]);
  assert.equal(tokens.checked, 1);
  assert.deepEqual(tokens.problems, []);

  const swapped = checkArithmetic([{ where: "t", text: "1000 tokens x 2 = 2000 bytes" }]);
  assert.ok(swapped.problems.some((problem) => /mixes/.test(problem)), swapped.problems.join("\n"));
});

test("arithmetic: a divisor interval that can be zero is a named problem", () => {
  const zero = checkArithmetic([{ where: "t", text: "6 ÷ 0 = 6" }]);
  assert.equal(zero.checked, 1);
  assert.ok(zero.problems.some((problem) => /zero/.test(problem)), zero.problems.join("\n"));
});

test("arithmetic: an exact sum carries a scale-aware tolerance", () => {
  const drift = checkArithmetic([{ where: "t", text: "1,000,000,000.1 + 0.2 = 1,000,000,000.3" }]);
  assert.deepEqual(drift.problems, [], drift.problems.join("\n"));

  const miss = checkArithmetic([{ where: "t", text: "999,999,999 + 0 = 1,000,000,000" }]);
  assert.equal(miss.problems.length, 1);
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

test("numbers: the spoken unit forms the formatter emits are read back", () => {
  assert.equal(numbersIn("five meters per second")[0]?.unit, "m/s");
  assert.equal(numbersIn("five frames per second")[0]?.unit, "frames/s");
  assert.equal(numbersIn("five hertz")[0]?.unit, "Hz");
  assert.equal(numbersIn("forty degrees Celsius")[0]?.unit, "°C");
  const ratio = numbersIn("five to one")[0];
  assert.ok(ratio !== undefined);
  assert.equal(ratio.unit, ":1");
  assert.equal(ratio.value, 5);
});

test("numbers: a spelled range's end is not a words ratio", () => {
  const explanation = makeExplanation("clean");
  const step = explanation.story.steps[0];
  assert.ok(step !== undefined);
  step.narration = "The round trips fall from {roundTrips:words} to one.";
  const rendered = renderExplanation(explanation);
  const narrations = rendered.steps.map((entry) => entry.texts.narration);
  assert.ok(narrations.some((text) => text.includes("from three to one")), narrations.join("\n"));
  assert.deepEqual(checkNumbers(explanation, rendered), [], "the count fact backs the spelled number");
});

test("numbers: a words ratio is backed by its :1 fact", () => {
  const explanation = makeExplanation("clean");
  const model = explanation.simModel;
  explanation.simModel = (params, variantName, t) => ({
    ...model(params, variantName, t),
    odds: { value: 3, unit: ":1" },
  });
  const step = explanation.story.steps[0];
  assert.ok(step !== undefined);
  step.narration = "The odds are {odds:words}.";
  const rendered = renderExplanation(explanation);
  assert.deepEqual(checkNumbers(explanation, rendered), [], "three to one is the :1 fact");
});

test("numbers: a words ratio with no :1 fact falls back to the number alone", () => {
  const [fallback] = numbersIn("three to one");
  assert.ok(fallback !== undefined);
  assert.equal(fallback.unit, ":1");
  assert.equal(fallback.ratioInWords, true);
  assert.equal(matchesFact(fallback, { value: 3, unit: ":1" }), true, "a real ratio fact matches");
  assert.equal(matchesFact(fallback, { value: 4, unit: ":1" }), false, "a :1 fact with another value is not bypassed");
  assert.equal(matchesFact(fallback, { value: 3, unit: "count" }), true, "the documented trade");
  assert.equal(matchesFact(fallback, { value: 4, unit: "count" }), false);

  const digit = numbersIn("3 to one")[0];
  assert.ok(digit !== undefined);
  assert.equal(digit.ratioInWords, undefined, "beside a digit the words are a ratio alone");
  assert.equal(matchesFact(digit, { value: 3, unit: "count" }), false);
});

test("numbers: a {speed:words} render is backed by the fact it formats", () => {
  const explanation = makeExplanation("clean");
  const model = explanation.simModel;
  explanation.simModel = (params, variantName, t) => ({
    ...model(params, variantName, t),
    speed: { value: 5, unit: "m/s" },
  });
  const step = explanation.story.steps[0];
  assert.ok(step !== undefined);
  step.narration = "The signal runs at {speed:words}.";
  const rendered = renderExplanation(explanation);
  assert.deepEqual(checkNumbers(explanation, rendered), []);
});

test("arithmetic: the spoken unit forms are re-done from the printed digits", () => {
  const hertz = checkArithmetic([{ where: "t", text: "16000 hertz x 0.5 s = 8000 samples" }]);
  assert.equal(hertz.checked, 1);
  assert.deepEqual(hertz.problems, []);

  const celsius = checkArithmetic([
    { where: "t", text: "20 degrees Celsius + 5 degrees Celsius = 25 degrees Celsius" },
  ]);
  assert.equal(celsius.checked, 1);
  assert.deepEqual(celsius.problems, []);

  const speed = checkArithmetic([
    { where: "t", text: "2 meters per second + 1 meter per second = 3 meters per second" },
  ]);
  assert.equal(speed.checked, 1);
  assert.deepEqual(speed.problems, []);
});

test("numbers: compound units, negated hedges, the tilde, U+2212, exact spellings and 3D", () => {
  assert.equal(numbersIn("343 m/s")[0]?.unit, "m/s");
  assert.equal(numbersIn("20 °C")[0]?.unit, "°C");

  assert.equal(numbersIn("no more than 5 calls")[0]?.hedge, "atmost");
  assert.equal(numbersIn("not more than 5 calls")[0]?.hedge, "atmost");
  assert.equal(numbersIn("no less than 5 calls")[0]?.hedge, "atleast");
  assert.equal(numbersIn("not less than 5 calls")[0]?.hedge, "atleast");
  assert.equal(numbersIn("about 5 calls")[0]?.hedge, "approx");
  assert.equal(numbersIn("~55 ms")[0]?.hedge, "approx");

  assert.equal(numbersIn("−5 volts")[0]?.value, -5);

  assert.deepEqual(numbersIn("3D and 2D").map((entry) => entry.value), []);

  const spelled = numbersIn("one thousand two hundred frames")[0];
  assert.ok(spelled !== undefined);
  assert.equal(spelled.step, 1, "a spelled number is exact, not a loose scale step");
  assert.equal(matchesFact(spelled, { value: 1150, unit: "frames" }), false);

  assert.deepEqual(numbersIn("three and four").map((entry) => entry.value), [3, 4]);
});

test("numbers: a negated hedge passes the audit in its own direction", () => {
  const atmost = makeExplanation("clean");
  const atmostStep = atmost.story.steps[1];
  assert.ok(atmostStep !== undefined);
  atmostStep.narration = "The turn makes no more than 120 calls.";
  assert.deepEqual(runContentAudit(atmost, renderExplanation(atmost)), []);

  const atleast = makeExplanation("clean");
  const atleastStep = atleast.story.steps[1];
  assert.ok(atleastStep !== undefined);
  atleastStep.narration = "The turn makes not less than 90 calls.";
  assert.deepEqual(runContentAudit(atleast, renderExplanation(atleast)), []);
});

test("runContentAudit: a declared illustrative phrase backs its number through every check", () => {
  const explanation = makeExplanation("clean");
  explanation.story.sources = explanation.story.sources.filter((source) => source.id !== "wire-budget");
  explanation.story.illustrative = ["capped at 1000 tokens"];
  const rendered = renderExplanation(explanation);
  assert.deepEqual(runContentAudit(explanation, rendered), []);
});

test("numbers: an illustrative phrase backs only its own whole quantity", () => {
  const text = "The retry waits about 120 ms and the frame takes 20 ms.";
  const found = numbersIn(text);
  const hundredTwenty = found.find((entry) => entry.value === 120);
  const twenty = found.find((entry) => entry.value === 20);
  assert.ok(hundredTwenty !== undefined && twenty !== undefined);
  assert.equal(isIllustrative(hundredTwenty, ["about 120 ms"], text), true);
  assert.equal(isIllustrative(twenty, ["about 120 ms"], text), false, "20 is not 120");

  const tokensText = "The frame is capped at 1000 tokens.";
  const thousand = numbersIn(tokensText).find((entry) => entry.value === 1000);
  assert.ok(thousand !== undefined);
  assert.equal(isIllustrative(thousand, ["1000 tokens"], tokensText), true);
  for (const value of [0, 10, 100]) {
    const smaller = { raw: String(value), value, step: 1, unit: "tokens" as const, hedge: null, at: 0 };
    assert.equal(isIllustrative(smaller, ["1000 tokens"], tokensText), false, `${value} is not 1000`);
  }

  const wrongUnit = { raw: "120", value: 120, step: 1, unit: "s" as const, hedge: null, at: 0 };
  assert.equal(isIllustrative(wrongUnit, ["about 120 ms"], text), false, "120 s is not 120 ms");
  assert.equal(isIllustrative(hundredTwenty, ["1000 tokens"], tokensText), false, "a different quantity backs nothing");
  assert.equal(isIllustrative(hundredTwenty, ["about 120 ms"], "No such phrase."), false);
});

test("challenge: a success number declared illustrative is backed", () => {
  const explanation = makeExplanation("clean");
  explanation.story.sources = explanation.story.sources.filter((source) => source.id !== "wire-budget");
  explanation.story.illustrative = ["1000 tokens"];
  const step = explanation.story.steps[1];
  assert.ok(step !== undefined && step.tryOut !== undefined);
  step.tryOut.success = "You made {frames} in 1000 tokens.";
  assert.deepEqual(checkChallenge(explanation), []);
});

test("review: a review.json without the record's shape is named, not thrown over", () => {
  const dir = mkdtempSync(join(tmpdir(), "viz-review-"));
  try {
    writeFileSync(join(dir, "review.json"), "{}");
    const evidence = { cells: [] } as unknown as EvidenceManifest;
    const problems = verifyReview({
      root: dir,
      sceneId: "clean",
      modelSha256: "m",
      storySha256: "s",
      renderedSha256: "r",
      artifactSha256: "a",
      evidence,
    });
    assert.ok(problems.length > 0);
    assert.ok(
      problems.every((problem) => problem.startsWith("review:")),
      problems.join("\n"),
    );
    assert.ok(problems.some((problem) => problem.includes('"sceneId"')), problems.join("\n"));

    writeFileSync(join(dir, "review.json"), JSON.stringify({ sceneId: 7, verdict: null }));
    const wrongTypes = verifyReview({
      root: dir,
      sceneId: "clean",
      modelSha256: "m",
      storySha256: "s",
      renderedSha256: "r",
      artifactSha256: "a",
      evidence,
    });
    assert.ok(wrongTypes.some((problem) => problem.includes('"sceneId"')), wrongTypes.join("\n"));
    assert.ok(wrongTypes.some((problem) => problem.includes("verdict")), wrongTypes.join("\n"));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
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

test("challenge: a reachable set the reader cannot produce is refused", () => {
  const outside = makeExplanation("clean");
  const outsideStep = outside.story.steps[1];
  assert.ok(outsideStep !== undefined && outsideStep.tryOut !== undefined);
  outsideStep.tryOut.reachable = [{ calls: 9 }];
  const outOfRange = checkChallenge(outside);
  assert.ok(outOfRange.some((problem) => problem.includes("outside its control's")), outOfRange.join("\n"));

  const ghost = makeExplanation("clean");
  const ghostStep = ghost.story.steps[1];
  assert.ok(ghostStep !== undefined && ghostStep.tryOut !== undefined);
  ghostStep.tryOut.reachable = [{ phantom: 1 }];
  const unknown = checkChallenge(ghost);
  assert.ok(
    unknown.some((problem) => problem.includes("neither a control nor a variant default")),
    unknown.join("\n"),
  );

  // A default key is only reachable at a value a variant actually starts
  // from: with no control, nothing can move `calls` to another value.
  const defaultOnly = makeExplanation("clean");
  defaultOnly.story.controls = [];
  const defaultStep = defaultOnly.story.steps[1];
  assert.ok(defaultStep !== undefined && defaultStep.tryOut !== undefined);
  defaultStep.tryOut.reachable = [{ calls: 6 }];
  const differing = checkChallenge(defaultOnly);
  assert.ok(
    differing.some((problem) => problem.includes('reaches "calls" at 6') && problem.includes("no variant starts from")),
    differing.join("\n"),
  );

  const startValue = makeExplanation("clean");
  startValue.story.controls = [];
  const startStep = startValue.story.steps[1];
  assert.ok(startStep !== undefined && startStep.tryOut !== undefined);
  startStep.tryOut.reachable = [{ calls: 5 }];
  const started = checkChallenge(startValue);
  assert.ok(
    !started.some((problem) => problem.includes("no variant starts from")),
    started.join("\n"),
  );

  // NaN bounds make the range comparison false for every value, so the
  // reachability proof would pass vacuously without the bounds check.
  const badBounds = makeExplanation("clean");
  const boundsStep = badBounds.story.steps[1];
  assert.ok(boundsStep !== undefined && boundsStep.tryOut !== undefined);
  badBounds.story.controls = [
    { id: "calls", label: "Calls", min: Number.NaN, max: Number.NaN, step: 1 },
  ];
  boundsStep.tryOut.reachable = [{ calls: 6 }];
  assert.ok(
    checkChallenge(badBounds).some((problem) => problem.includes("unusable")),
    checkChallenge(badBounds).join("\n"),
  );
});

test("runContentAudit: the clean fixture passes every content check", () => {
  assert.deepEqual(audit("clean"), []);
});
