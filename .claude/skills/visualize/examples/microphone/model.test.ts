import { test } from "node:test";
import assert from "node:assert/strict";
import { fact } from "../../kit/model/facts.ts";
import explanation from "./explanation.ts";
import { simModel } from "./model.ts";

test("samples, bytes and frames follow the capture shape", () => {
  for (const seconds of [0.5, 1, 2, 4]) {
    const sim = simModel({ seconds }, "word", 0);
    assert.equal(fact(sim, "seconds").value, seconds);
    assert.equal(fact(sim, "samples").value, 16000 * seconds);
    assert.equal(fact(sim, "bytes").value, 32000 * seconds);
    assert.equal(fact(sim, "frames").value, Math.round(seconds / 0.02));
  }
});

test("the variants carry the promised counts", () => {
  const word = simModel({ seconds: 0.5 }, "word", 0);
  assert.equal(fact(word, "samples").value, 8000);
  assert.equal(fact(word, "bytes").value, 16000);
  assert.equal(fact(word, "frames").value, 25);
  const sentence = simModel({ seconds: 2 }, "sentence", 0);
  assert.equal(fact(sentence, "samples").value, 32000);
  assert.equal(fact(sentence, "bytes").value, 64000);
  assert.equal(fact(sentence, "frames").value, 100);
});

test("the capture constants hold for every variant", () => {
  for (const variant of explanation.story.variants) {
    const sim = simModel({ ...variant.defaults }, variant.name, 0);
    assert.equal(fact(sim, "sampleRate").value, 16000);
    assert.equal(fact(sim, "bitDepth").value, 16);
    assert.equal(fact(sim, "bytesPerSample").value, 2);
    assert.equal(fact(sim, "frameMs").value, 20);
    assert.equal(fact(sim, "framesPerSecond").value, 50);
    assert.equal(fact(sim, "framesPerSecond").unit, "frames/s", "a rate is not a count of frames");
    assert.equal(fact(sim, "nyquist").value, fact(sim, "sampleRate").value / 2);
  }
});

test("the printed equation holds at every variant", () => {
  for (const variant of explanation.story.variants) {
    const sim = simModel({ ...variant.defaults }, variant.name, 0);
    assert.equal(
      fact(sim, "sampleRate").value * fact(sim, "seconds").value,
      fact(sim, "samples").value,
    );
    assert.equal(
      fact(sim, "bytes").value,
      fact(sim, "samples").value * fact(sim, "bytesPerSample").value,
    );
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
