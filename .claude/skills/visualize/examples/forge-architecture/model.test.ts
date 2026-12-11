import { test } from "node:test";
import assert from "node:assert/strict";
import { fact } from "../../kit/model/facts.ts";
import explanation from "./explanation.ts";
import { simModel } from "./model.ts";

test("frames, tool frames and round trips follow the turn shape", () => {
  for (let calls = 0; calls <= 5; calls += 1) {
    const sim = simModel({ toolCalls: calls }, "quick", 0);
    assert.equal(fact(sim, "toolCalls").value, calls);
    assert.equal(fact(sim, "toolFrames").value, 2 * calls);
    assert.equal(fact(sim, "textFrames").value, 1 + calls);
    assert.equal(fact(sim, "frames").value, 3 + 3 * calls);
    assert.equal(fact(sim, "roundTrips").value, calls + 1);
    assert.equal(fact(sim, "promptFrames").value, 1);
    assert.equal(fact(sim, "resultFrames").value, 1);
  }
});

test("the baselines' turns carry the model's frame counts", () => {
  const oneCall = simModel({ toolCalls: 1 }, "tool-heavy", 0);
  assert.equal(fact(oneCall, "frames").value, 6);
  const threeCalls = simModel({ toolCalls: 3 }, "tool-heavy", 0);
  assert.equal(fact(threeCalls, "frames").value, 12);
});

test("the variants carry the promised counts", () => {
  const quick = simModel({ toolCalls: 0 }, "quick", 0);
  assert.equal(fact(quick, "frames").value, 3);
  assert.equal(fact(quick, "toolFrames").value, 0);
  assert.equal(fact(quick, "roundTrips").value, 1);
  const heavy = simModel({ toolCalls: 3 }, "tool-heavy", 0);
  assert.equal(fact(heavy, "frames").value, 12);
  assert.equal(fact(heavy, "toolFrames").value, 6);
  assert.equal(fact(heavy, "roundTrips").value, 4);
});

test("the printed equation holds at every call count", () => {
  for (const calls of [0, 1, 3, 5]) {
    const sim = simModel({ toolCalls: calls }, "quick", 0);
    const left =
      fact(sim, "promptFrames").value +
      fact(sim, "textFrames").value +
      fact(sim, "toolFrames").value +
      fact(sim, "resultFrames").value;
    assert.equal(left, fact(sim, "frames").value);
  }
});

test("every story claim holds for every variant", () => {
  for (const variant of explanation.story.variants) {
    const params = { ...variant.defaults };
    const sim = simModel(params, variant.name, 0);
    for (const claim of explanation.story.claims) {
      assert.equal(claim.test(sim, params, variant.name), true, claim.text);
    }
  }
});

test("the challenge starts unsolved and the reachable set solves it", () => {
  const step = explanation.story.steps.find((candidate) => candidate.tryOut !== undefined);
  assert.ok(step?.tryOut !== undefined);
  const tryOut = step.tryOut;
  for (const variant of explanation.story.variants) {
    const params = { ...variant.defaults };
    assert.equal(tryOut.check(simModel(params, variant.name, 0), params, variant.name), false);
    for (const reach of tryOut.reachable) {
      const solved = { ...params, ...reach };
      assert.equal(tryOut.check(simModel(solved, variant.name, 0), solved, variant.name), true);
    }
  }
});
