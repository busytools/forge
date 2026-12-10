import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import type {
  Explanation,
  SceneController,
  SceneModule,
  Sim,
  Step,
  Story,
  Unit,
} from "./types.ts";
import { formatFact, formatNumber, numberWords, UNIT_SYMBOL, UNIT_WORD } from "./units.ts";
import { convertValue, matchesFact } from "./facts.ts";
import { renderText } from "./slots.ts";
import { purity, renderExplanation } from "./resolve.ts";
import { validateStory } from "./story.ts";
import { spokenText } from "./spoken.ts";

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

function step(overrides: Partial<Step> = {}): Step {
  return {
    step: 1,
    tab: null,
    title: "A step",
    narration: "Nothing to see.",
    focus: null,
    camera: { preset: "front" },
    callouts: [],
    ...overrides,
  };
}

function story(overrides: Partial<Story> = {}): Story {
  return {
    title: "A story",
    about: "A short look at the subject.",
    sceneId: "test",
    modes: ["2d"],
    variants: [{ name: "quick", label: "Quick", defaults: { calls: 2 } }],
    controls: [],
    telemetry: [],
    steps: [step({ step: 1 }), step({ step: 2 })],
    claims: [],
    coverage: {
      source: "a reference",
      topics: [
        { topic: "one", where: "step:1" },
        { topic: "two", where: "step:2" },
        { topic: "three", where: "step:1" },
        { topic: "four", where: "step:2" },
      ],
    },
    sources: [],
    illustrative: [],
    allow: [],
    ...overrides,
  };
}

function explanation(overrides: Partial<Explanation> = {}): Explanation {
  return {
    simModel: (params) => ({
      calls: { value: params["calls"] ?? 0, unit: "calls" },
      frames: { value: (params["calls"] ?? 0) + 2, unit: "frames" },
    }),
    story: story(),
    scenes: { "2d": stubScene("strip") },
    ...overrides,
  };
}

test("units: every unit formats in every slot style", () => {
  const units = Object.keys(UNIT_SYMBOL) as Unit[];
  for (const unit of units) {
    const fact = { value: 12, unit };
    assert.equal(formatFact(fact, "unit"), `12${UNIT_SYMBOL[unit]}`);
    assert.equal(formatFact(fact, "bare"), "12");
    assert.equal(formatFact(fact, "words"), unit === "count" ? "twelve" : `twelve${UNIT_WORD[unit]}`);
    assert.equal(formatFact(fact, "about"), `about 12${UNIT_SYMBOL[unit]}`);
    assert.equal(formatFact(fact, "atleast"), `at least 12${UNIT_SYMBOL[unit]}`);
    assert.equal(formatFact(fact, "atmost"), `at most 12${UNIT_SYMBOL[unit]}`);
  }
  assert.equal(formatFact({ value: 40, unit: "%" }), "40%");
  assert.equal(formatFact({ value: 3, unit: ":1" }), "3:1");
  assert.equal(formatFact({ value: 2.5, unit: "x" }), "2.5x");
  assert.equal(formatFact({ value: 3, unit: "count" }), "3");
  assert.equal(formatFact({ value: 3, unit: "count", precision: 0 }, "words"), "three");
});

test("units: a worded fact singularizes one and keeps the digits fallback", () => {
  assert.equal(formatFact({ value: 1, unit: "mm" }, "words"), "one millimeter");
  assert.equal(formatFact({ value: 1, unit: "frames" }, "words"), "one frame");
  assert.equal(formatFact({ value: 1, unit: "count" }, "words"), "one");
  assert.equal(formatFact({ value: 2, unit: "frames" }, "words"), "two frames");
  assert.equal(formatFact({ value: 1, unit: "%" }, "words"), "one percent");
  assert.equal(formatFact({ value: 1, unit: "x" }, "words"), "one times");
  assert.equal(formatFact({ value: 1.5, unit: "mm" }, "words"), "1.5 mm", "a decimal falls back to digits");
  assert.equal(formatFact({ value: 1_000_000, unit: "mm" }, "words"), "1000000 mm", "out of range keeps digits");
});

test("units: rounding is half up to the fact's precision", () => {
  assert.equal(formatNumber(2.5, 0), "3");
  assert.equal(formatNumber(-2.5, 0), "-3");
  assert.equal(formatNumber(2.675, 2), "2.68");
  assert.equal(formatNumber(55, 0), "55");
  assert.equal(formatNumber(55, 1), "55.0");
  assert.equal(formatNumber(0.5), "0.5");
  assert.equal(numberWords(75), "seventy-five");
  assert.equal(numberWords(1200), "one thousand two hundred");
  assert.equal(numberWords(2.5), null);
});

test("units: conversion stays inside a family and a unit swap fails", () => {
  assert.equal(convertValue(55, "mm", "m"), 0.055);
  assert.equal(convertValue(0.5, "s", "ms"), 500);
  assert.equal(convertValue(2, "kHz", "Hz"), 2000);
  assert.equal(convertValue(55, "mm", "ms"), null);
  assert.equal(convertValue(1, "count", "calls"), null);

  const printed = (value: number, unit: Unit | null, step = 0.5) => ({
    value,
    unit,
    step,
    hedge: null,
  });
  const pad = { value: 55, unit: "mm" as const };
  assert.equal(matchesFact(printed(55, "mm"), pad), true);
  assert.equal(matchesFact(printed(0.055, "m", 0.0005), pad), true);
  assert.equal(matchesFact(printed(55, "m"), pad), false, "55 m is not 55 mm");
  assert.equal(matchesFact(printed(55, null), pad), true, "a unitless mention of the value");
  assert.equal(matchesFact(printed(55, "s"), pad), false, "a different family");
  assert.equal(matchesFact(printed(0.5, "s", 0.05), { value: 500, unit: "ms" }), true);
});

test("units: the half-step converts with the value, so a coarse unit cannot pass a fine fact", () => {
  const printed = (value: number, unit: Unit | null, step: number) => ({
    value,
    unit,
    step,
    hedge: null,
  });
  assert.equal(
    matchesFact(printed(600, "ms", 1), { value: 0.5, unit: "s" }),
    false,
    "600 ms is 0.1 s from 0.5 s; half of one millisecond in seconds must not cover it",
  );
  assert.equal(
    matchesFact(printed(500, "mm", 1), { value: 1, unit: "m" }),
    false,
    "500 mm is half a metre from 1 m; half of one millimetre in metres must not cover it",
  );
  assert.equal(matchesFact(printed(500, "ms", 1), { value: 0.5, unit: "s" }), true);
  assert.equal(matchesFact(printed(0.5, "s", 0.1), { value: 500, unit: "ms" }), true);
  assert.equal(matchesFact(printed(2, "kHz", 1), { value: 2000, unit: "Hz" }), true);
  assert.equal(matchesFact(printed(2000, "Hz", 1), { value: 2, unit: "kHz" }), true);
});

test("units: a half-up tie lands on one neighbour only", () => {
  const printed = (value: number) => ({ value, unit: "count" as Unit, step: 1, hedge: null });
  assert.equal(matchesFact(printed(3), { value: 2.5, unit: "count" }), true, "2.5 prints as 3");
  assert.equal(matchesFact(printed(3), { value: 3.5, unit: "count" }), false, "3.5 prints as 4");
  assert.equal(matchesFact(printed(-3), { value: -2.5, unit: "count" }), true, "-2.5 prints as -3");
  assert.equal(matchesFact(printed(-3), { value: -3.5, unit: "count" }), false, "-3.5 prints as -4");
});

test("units: the epsilon is scale-tiny, so a whole unit away never passes", () => {
  assert.equal(
    matchesFact({ value: 999_999_999, unit: "count", step: 1, hedge: null }, { value: 1e9, unit: "count" }),
    false,
  );
});

test("units: a rate is not a count of its numerator", () => {
  assert.equal(
    matchesFact({ value: 50, unit: "frames", step: 1, hedge: null }, { value: 50, unit: "frames/s" }),
    false,
  );
  assert.equal(
    matchesFact({ value: 50, unit: "frames/s", step: 1, hedge: null }, { value: 50, unit: "frames/s" }),
    true,
  );
});

test("units: hedges widen a match in their own direction", () => {
  const slack = { value: 73.2, unit: "mm" as const };
  const printed = (value: number, hedge: "approx" | "atleast" | "atmost" | null) => ({
    value,
    unit: "mm" as const,
    step: 1,
    hedge,
  });
  assert.equal(matchesFact(printed(73, null), slack), true);
  assert.equal(matchesFact(printed(75, null), slack), false);
  assert.equal(matchesFact(printed(75, "approx"), slack), true);
  assert.equal(matchesFact(printed(50, "atleast"), slack), false);
  assert.equal(matchesFact(printed(70, "atleast"), slack), true);
  assert.equal(matchesFact(printed(80, "atmost"), slack), true);
  assert.equal(matchesFact(printed(100, "atmost"), slack), false);
});

test("slots: every style resolves and a missing path fails naming it", () => {
  const sim: Sim = {
    pad: { value: 55, unit: "mm", precision: 0 },
    ratio: { value: 3, unit: ":1" },
    mult: { value: 2.5, unit: "x" },
    share: { value: 40, unit: "%" },
    calls: { value: 3, unit: "calls" },
  };
  assert.equal(
    renderText("{pad}|{pad:bare}|{pad:words}|{pad:about}|{pad:atleast}|{pad:atmost}", sim).text,
    "55 mm|55|fifty-five millimeters|about 55 mm|at least 55 mm|at most 55 mm",
  );
  assert.equal(renderText("{ratio}", sim).text, "3:1");
  assert.equal(renderText("{ratio:words}", sim).text, "three to one");
  assert.equal(renderText("{mult}", sim).text, "2.5x");
  assert.equal(renderText("{mult:words}", sim).text, "2.5x", "a decimal falls back to digits");
  assert.equal(renderText("{share:words}", sim).text, "forty percent");
  assert.equal(renderText("{calls}", sim).text, "3 calls");
  assert.throws(() => renderText("{nope}", sim), /nope/);
  assert.throws(() => renderText("{pad:loud}", sim), /unknown style/);
  assert.equal(renderText("{pad", sim).text, "{pad", "an unclosed brace stays literal");
});

test("slots: markers are stripped and their windows are character shares", () => {
  const sim: Sim = { calls: { value: 2, unit: "calls" } };
  const rendered = renderText("The [composer sends {calls}|composer] now.", sim);
  assert.equal(rendered.text, "The composer sends 2 calls now.");
  assert.equal(rendered.slotCount, 1);
  assert.equal(rendered.links.length, 1);
  const link = rendered.links[0];
  assert.ok(link !== undefined);
  assert.equal(link.part, "composer");
  const start = rendered.text.indexOf("composer sends 2 calls");
  assert.ok(Math.abs(link.startFraction - start / rendered.text.length) < 1e-9);
  assert.ok(Math.abs(link.endFraction - (start + "composer sends 2 calls".length) / rendered.text.length) < 1e-9);
});

test("resolve: every step and variant renders at the step's at", () => {
  const built = explanation({
    simModel: (params, _variant, t = 0) => ({
      calls: { value: params["calls"] ?? 0, unit: "calls" },
      frames: { value: (params["calls"] ?? 0) + 2, unit: "frames" },
      at: { value: t, unit: "s" },
    }),
    story: story({
      variants: [
        { name: "quick", label: "Quick", defaults: { calls: 2 } },
        { name: "slow", label: "Slow", defaults: { calls: 5 } },
      ],
      steps: [
        step({
          step: 1,
          title: "The composer",
          narration: "The [composer|composer] sends {calls:words} over {at}.",
          at: 3,
        }),
        step({ step: 2, title: "Done", narration: "The end." }),
      ],
    }),
  });
  const rendered = renderExplanation(built);
  assert.deepEqual(rendered.variants, ["quick", "slow"]);
  assert.equal(rendered.steps.length, 4);
  assert.deepEqual(
    rendered.steps.map((entry) => `${entry.step}:${entry.variant}`),
    ["1:quick", "1:slow", "2:quick", "2:slow"],
  );
  const first = rendered.steps[0];
  assert.ok(first !== undefined);
  assert.deepEqual(first.params, { calls: 2 });
  assert.equal(first.texts.narration, "The composer sends two calls over 3 s.");
  assert.equal(first.texts.title, "The composer");
  assert.equal(first.slotCount, 2);
  assert.equal(first.texts.voiceLinks.length, 1);
  assert.equal(first.texts.voiceLinks[0]?.part, "composer");
  assert.equal(rendered.slotCount, 4, "two slots on step 1, none on step 2, per variant");
  const second = rendered.steps[1];
  assert.ok(second !== undefined);
  assert.equal(second.sim["at"]?.value, 3);
});

test("resolve: a dangling slot fails naming the path", () => {
  const built = explanation({
    story: story({
      steps: [step({ step: 1, narration: "A {missing} thing." }), step({ step: 2 })],
    }),
  });
  assert.throws(() => renderExplanation(built), /missing/);
});

test("story: a declared mode without a scene fails", () => {
  const problems = validateStory(story({ modes: ["2d", "3d"] }), { "2d": stubScene("strip") });
  assert.ok(problems.some((problem) => problem.includes('mode "3d"')));
});

test("story: a scene naming an unknown primitive fails", () => {
  const problems = validateStory(story(), { "2d": stubScene("mysteryPart") });
  assert.ok(problems.some((problem) => problem.includes("mysteryPart")));
});

test("story: steps must be contiguous and at least two", () => {
  const noncontiguous = validateStory(
    story({ steps: [step({ step: 1 }), step({ step: 3 })] }),
    { "2d": stubScene("strip") },
  );
  assert.ok(noncontiguous.some((problem) => problem.includes("contiguously")));
  const one = validateStory(story({ steps: [step({ step: 1 })] }), { "2d": stubScene("strip") });
  assert.ok(one.some((problem) => problem.includes("at least two steps")));
});

test("story: a step params naming a variant key fails", () => {
  const problems = validateStory(
    story({
      variants: [{ name: "quick", label: "Quick", defaults: { calls: 2 } }],
      steps: [step({ step: 1, params: { calls: 9 } }), step({ step: 2 })],
    }),
    { "2d": stubScene("strip") },
  );
  assert.ok(problems.some((problem) => problem.includes('variant key "calls"')));
});

test("story: a claim, a coverage place and a deferred core topic are validated", () => {
  const claim = validateStory(
    story({ claims: [{ text: "it works", step: 9, test: () => true }] }),
    { "2d": stubScene("strip") },
  );
  assert.ok(claim.some((problem) => problem.includes("step 9")));

  const place = validateStory(
    story({
      coverage: {
        source: "a reference",
        topics: [{ topic: "one", where: "lab" }],
      },
    }),
    { "2d": stubScene("strip") },
  );
  assert.ok(place.some((problem) => problem.includes('placed at "lab"')));

  const deferred = validateStory(
    story({
      coverage: {
        source: "a reference",
        topics: [{ topic: "the session", core: true, where: "deferred" }],
      },
    }),
    { "2d": stubScene("strip") },
  );
  assert.ok(deferred.some((problem) => problem.includes("has no why")));
  assert.ok(deferred.some((problem) => problem.includes("not mentioned in the about text")));
});

test("story: at least one variant is required", () => {
  const problems = validateStory(story({ variants: [] }), { "2d": stubScene("strip") });
  assert.ok(problems.some((problem) => problem.includes("at least one variant")));
});

test("story: a control's bounds must be finite and ordered", () => {
  const nan = validateStory(
    story({ controls: [{ id: "calls", label: "Calls", min: Number.NaN, max: Number.NaN, step: 1 }] }),
    { "2d": stubScene("strip") },
  );
  assert.ok(
    nan.some((problem) => problem.includes('control "calls"') && problem.includes("non-finite")),
    nan.join("\n"),
  );

  const inverted = validateStory(
    story({ controls: [{ id: "calls", label: "Calls", min: 8, max: 0, step: 1 }] }),
    { "2d": stubScene("strip") },
  );
  assert.ok(inverted.some((problem) => problem.includes("above max")), inverted.join("\n"));

  const finite = validateStory(
    story({ controls: [{ id: "calls", label: "Calls", min: 0, max: 8, step: 1 }] }),
    { "2d": stubScene("strip") },
  );
  assert.deepEqual(finite, []);
});

test("story: a step accent must be one of the palette's five tokens and a focused part", () => {
  const unknown = validateStory(
    story({
      steps: [
        step({ step: 1, focus: ["composer"], accents: { composer: "mauve" } }),
        step({ step: 2 }),
      ],
    }),
    { "2d": stubScene("strip") },
  );
  assert.ok(unknown.some((problem) => problem.includes('"mauve"')), unknown.join("\n"));

  const known = validateStory(
    story({
      steps: [
        step({ step: 1, focus: ["composer"], accents: { composer: "teal" } }),
        step({ step: 2 }),
      ],
    }),
    { "2d": stubScene("strip") },
  );
  assert.deepEqual(known, []);

  // A key the step does not focus is a typo the scene silently drops.
  const unfocused = validateStory(
    story({
      steps: [
        step({ step: 1, focus: ["composer"], accents: { composr: "teal" } }),
        step({ step: 2 }),
      ],
    }),
    { "2d": stubScene("strip") },
  );
  assert.ok(
    unfocused.some((problem) => problem.includes('"composr"') && problem.includes("does not focus")),
    unfocused.join("\n"),
  );
});

test("story: at most two callouts per step, a kebab-case scene id, and a manifest scene per mode", () => {
  const crowded = validateStory(
    story({
      steps: [
        step({
          step: 1,
          callouts: [
            { target: "a", label: "a" },
            { target: "b", label: "b" },
            { target: "c", label: "c" },
          ],
        }),
        step({ step: 2 }),
      ],
    }),
    { "2d": stubScene("strip") },
  );
  assert.ok(
    crowded.some((problem) => problem.includes("step 1") && problem.includes("callouts")),
    crowded.join("\n"),
  );

  const badId = validateStory(story({ sceneId: "Bad Id" }), { "2d": stubScene("strip") });
  assert.ok(badId.some((problem) => problem.includes('sceneId "Bad Id"')), badId.join("\n"));
  assert.deepEqual(validateStory(story({ sceneId: "a-2d-page" }), { "2d": stubScene("strip") }), []);

  const manifest = { modes: { "2d": { primitives: ["strip"] } } };
  const missing = validateStory(story({ modes: ["2d", "3d"] }), undefined, manifest);
  assert.ok(missing.some((problem) => problem.includes('mode "3d"')), missing.join("\n"));

  const unknown = validateStory(story(), undefined, { modes: { "2d": { primitives: ["mysteryPart"] } } });
  assert.ok(unknown.some((problem) => problem.includes("mysteryPart")), unknown.join("\n"));

  const empty = validateStory(story(), undefined, { modes: { "2d": { primitives: [] } } });
  assert.ok(empty.some((problem) => problem.includes("declares no PRIMITIVES")), empty.join("\n"));
});

test("purity: a clean model passes and the clock and random source are trapped", () => {
  assert.deepEqual(purity(explanation()), []);

  const clock = explanation({
    simModel: (params) => ({
      calls: { value: params["calls"] ?? 0, unit: "calls" },
      now: { value: Date.now() % 1000, unit: "count" },
    }),
  });
  assert.ok(purity(clock).some((problem) => problem.includes("Date.now")));

  const random = explanation({
    simModel: (params) => ({
      calls: { value: params["calls"] ?? 0, unit: "calls" },
      roll: { value: Math.random(), unit: "count" },
    }),
  });
  assert.ok(purity(random).some((problem) => problem.includes("Math.random")));

  assert.ok(Date.now() > 2000, "the real clock is restored after a check");
});

test("purity: new Date, process.env and process.hrtime are impure", () => {
  const dated = explanation({
    simModel: (params) => ({
      calls: { value: params["calls"] ?? 0, unit: "calls" },
      year: { value: new Date().getFullYear(), unit: "count" },
    }),
  });
  assert.ok(purity(dated).some((problem) => problem.includes("new Date")), purity(dated).join("\n"));

  const ambient = explanation({
    simModel: (params) => ({
      calls: { value: params["calls"] ?? 0, unit: "calls" },
      home: { value: (process.env["HOME"] ?? "").length, unit: "count" },
    }),
  });
  assert.ok(purity(ambient).some((problem) => problem.includes("process.env")), purity(ambient).join("\n"));

  const timed = explanation({
    simModel: (params) => ({
      calls: { value: params["calls"] ?? 0, unit: "calls" },
      ticks: { value: process.hrtime()[0], unit: "count" },
    }),
  });
  assert.ok(purity(timed).some((problem) => problem.includes("process.hrtime")), purity(timed).join("\n"));

  assert.ok(new Date().getFullYear() >= 2026, "the real Date is restored");
  assert.equal(typeof process.env, "object", "the real env is restored");
  assert.ok(Array.isArray(process.hrtime()), "the real hrtime is restored");
});

test("purity: a bare Date() call is a clock read, and Date, Date.now and process.env are restored", () => {
  const realDate = globalThis.Date;
  const realNow = Date.now;
  const called = explanation({
    simModel: (params) => ({
      calls: { value: params["calls"] ?? 0, unit: "calls" },
      stamp: { value: Date().length, unit: "count" },
    }),
  });
  const problems = purity(called);
  assert.ok(problems.some((problem) => problem.includes("Date()")), problems.join("\n"));
  assert.equal(globalThis.Date, realDate, "the real Date is restored");
  assert.equal(Date.now, realNow, "the real Date.now is restored");
  assert.equal(typeof Date(), "string", "a Date() call reads the real clock again");
  assert.equal(typeof process.env, "object", "the real env is restored");
  assert.ok(Object.keys(process.env).length > 0, "the env getter answers again");
});

test("purity: a model reading a file is impure", () => {
  const reading = explanation({
    simModel: (params) => {
      const bytes = readFileSync(new URL(import.meta.url), "utf8").length;
      return {
        calls: { value: params["calls"] ?? 0, unit: "calls" },
        bytes: { value: bytes, unit: "bytes" },
      };
    },
  });
  const problems = purity(reading);
  assert.ok(problems.some((problem) => problem.includes("fs.readFileSync")), problems.join("\n"));
  assert.ok(readFileSync(new URL(import.meta.url), "utf8").length > 0, "the file API is restored");
});

test("spoken: the lexicon is whole-word, case-insensitive and longest first", () => {
  assert.equal(
    spokenText("The MCP server and the mcp server.", {
      MCP: "em see pee",
      "MCP server": "em see pee server",
    }),
    "The em see pee server and the em see pee server.",
  );
  assert.equal(spokenText("concatenate cat.", { cat: "kat" }), "concatenate kat.");
});

test("spoken: the source's normalizer is ported", () => {
  assert.equal(
    spokenText("An LRU cache answers every lookup in O(1) time."),
    "An LRU cache answers every lookup in big O of 1 time.",
  );
  assert.equal(
    spokenText("Aspect ratio is 16:9 at 12:30:45."),
    "Aspect ratio is 16 to 9 at 12:30:45.",
  );
  assert.equal(
    spokenText("Pressure rises 26× across the compressor, or 30x at takeoff."),
    "Pressure rises 26 times across the compressor, or 30 times at takeoff.",
  );
  assert.equal(
    spokenText("Throat ΔP reaches 14 kPa at 45 m/s, atomizing droplets to 33 µm through a 1.2 mm nozzle."),
    "Throat pressure drop reaches 14 kilopascals at 45 meters per second, atomizing droplets to 33 micrometers through a 1.2 millimeters nozzle.",
  );
  assert.equal(
    spokenText("Set throttle ≥85% and capacity ≤3 to watch A → B and B ↔ C."),
    "Set throttle at least 85% and capacity at most 3 to watch A to B and B and C.",
  );
  assert.equal(
    spokenText("Follow [A|ay] → {B} in O(1) time with ΔP ≥ 12 kPa and 8:1 ratio (26×)."),
    "Follow ay to bee in big O of 1 time with pressure drop at least 12 kilopascals and 8 to 1 ratio (26 times).",
  );
});
