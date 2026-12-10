import { test } from "node:test";
import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import type { ClipManifest } from "../kit/model/records.ts";
import { renderExplanation } from "../kit/model/resolve.ts";
import {
  applyLexicon as kitApplyLexicon,
  normalizeSpoken as kitNormalizeSpoken,
  spokenText,
} from "../kit/model/spoken.ts";
import { makeExplanation } from "../fixtures/make.ts";
import { applyLexicon, wrongLexicon } from "./lexicon.ts";
import { normalizeSpoken } from "./normalize.ts";
import { buildManifest, clipDurationMs, encodeWav, padClip, sha256, type SynthSource } from "./voice.ts";

function fakeSource(): SynthSource {
  const audio = Buffer.from([1, 2, 3]).toString("base64");
  return {
    async synthesize(spoken) {
      return { durationMs: spoken.length * 10, type: "audio/wav", audio };
    },
  };
}

function trackOf(manifest: ClipManifest, variant: string): ClipManifest["variants"][string] {
  const track = manifest.variants[variant];
  if (track === undefined) throw new Error(`no track for variant ${variant}`);
  return track;
}

test("lexicon: whole-word, case-insensitive, longest key first", () => {
  const lexicon = { MCP: "em see pee", "MCP server": "em see pee server" };
  assert.equal(
    applyLexicon("The MCP server answers; an mcp client waits.", lexicon),
    "The em see pee server answers; an em see pee client waits.",
  );
  assert.equal(applyLexicon("MCPS stays a name", lexicon), "MCPS stays a name");
  assert.equal(applyLexicon("xMCP stays a name", lexicon), "xMCP stays a name");
  assert.equal(applyLexicon("nothing to change", {}), "nothing to change");
});

test("lexicon: the voice copy and the kit copy substitute the same way", () => {
  const lexicon = { "MCP server": "em see pee server", MCP: "em see pee", kokoro: "koh koh roh" };
  const text = "The MCP server and MCP speak Kokoro.";
  assert.equal(applyLexicon(text, lexicon), kitApplyLexicon(text, lexicon));
  assert.equal(applyLexicon(text, lexicon), "The em see pee server and em see pee speak koh koh roh.");
});

test("normalizer: units, ratios, multipliers and symbols read as words", () => {
  assert.equal(
    normalizeSpoken("a 55 mm gap at 30× and 2:1"),
    "a 55 millimeters gap at 30 times and 2 to 1",
  );
  assert.equal(normalizeSpoken("O(n^2) grows"), "big O of n squared grows");
  assert.equal(normalizeSpoken("≥ 3 and ≤ 5"), "at least 3 and at most 5");
  assert.equal(
    normalizeSpoken("ΔP of 5 kPa and 3 m/s"),
    "pressure drop of 5 kilopascals and 3 meters per second",
  );
  assert.equal(normalizeSpoken("[MCP|em see pee] runs {A}"), "MCP runs ay");
});

test("normalizer: the voice copy and the kit copy agree", () => {
  const corpus = [
    "O(n log n) grows",
    "ΔP of 5 kPa",
    "a 55 mm gap, 30× faster, 2:1 ratio, 16px text",
    "≥ 3 → 5 ↔ 6",
    "[MCP|em see pee] speaks {A} and {frames}",
    "5 µm and 2 μm",
  ];
  for (const text of corpus) assert.equal(normalizeSpoken(text), kitNormalizeSpoken(text), text);
});

test("manifest: every step and variant carries its hash, duration and audio", async () => {
  const explanation = makeExplanation("clean");
  const rendered = renderExplanation(explanation);
  const manifest = await buildManifest(rendered, {}, fakeSource(), "af_heart", "test-model");

  assert.equal(manifest.voice, "af_heart");
  assert.equal(manifest.model, "test-model");
  assert.deepEqual(Object.keys(manifest.variants), ["quick", "slow"]);
  const audio = Buffer.from([1, 2, 3]).toString("base64");

  for (const variant of rendered.variants) {
    const track = trackOf(manifest, variant);
    assert.equal(track.length, explanation.story.steps.length);
    assert.deepEqual(
      track.map((entry) => entry.step),
      explanation.story.steps.map((step) => step.step),
    );
    for (const entry of track) {
      const step = rendered.steps.find(
        (candidate) => candidate.variant === variant && candidate.step === entry.step,
      );
      assert.ok(step !== undefined);
      const spoken = spokenText(step.texts.narration, {});
      assert.equal(entry.textSha256, createHash("sha256").update(spoken).digest("hex"));
      assert.equal(entry.textSha256, sha256(spoken));
      assert.equal(entry.durationMs, spoken.length * 10);
      assert.equal(entry.type, "audio/wav");
      assert.equal(entry.audio, audio);
    }
  }
});

test("manifest: a wrong lexicon entry changes the text hash", async () => {
  const rendered = renderExplanation(makeExplanation("clean"));
  const lexicon = { composer: "composer" };
  const right = await buildManifest(rendered, lexicon, fakeSource(), "af_heart", "test-model");
  const wrong = await buildManifest(rendered, wrongLexicon(lexicon), fakeSource(), "af_heart", "test-model");
  assert.notEqual(trackOf(right, "quick")[0]?.textSha256, trackOf(wrong, "quick")[0]?.textSha256);
  assert.throws(() => wrongLexicon({}), /needs at least one lexicon/);
});

test("duration: padding and the WAV header agree with the sample count", () => {
  const rate = 1000;
  const speech = new Float32Array(1000);
  speech[0] = 1;
  speech[500] = 1;
  speech[999] = 1;
  const padded = padClip(speech, rate);

  assert.equal(padded.length, 150 + 1000 + 350);
  assert.equal(clipDurationMs(padded, rate), 1500);
  assert.equal(clipDurationMs(new Float32Array(100), 24000), 4);

  const wav = encodeWav(padded, rate);
  assert.equal(wav.length, 44 + padded.length * 2);
  assert.equal(wav.toString("ascii", 0, 4), "RIFF");
  assert.equal(wav.readUInt32LE(4), 36 + padded.length * 2);
  assert.equal(wav.toString("ascii", 8, 16), "WAVEfmt ");
  assert.equal(wav.readUInt32LE(16), 16);
  assert.equal(wav.readUInt16LE(20), 1);
  assert.equal(wav.readUInt16LE(22), 1);
  assert.equal(wav.readUInt32LE(24), rate);
  assert.equal(wav.readUInt32LE(28), rate * 2);
  assert.equal(wav.readUInt16LE(32), 2);
  assert.equal(wav.readUInt16LE(34), 16);
  assert.equal(wav.toString("ascii", 36, 40), "data");
  assert.equal(wav.readUInt32LE(40), padded.length * 2);

  // Lead silence, a faded first sample, a full-scale middle, a faded last.
  assert.equal(wav.readInt16LE(44 + 149 * 2), 0);
  assert.equal(wav.readInt16LE(44 + 150 * 2), 0);
  assert.equal(wav.readInt16LE(44 + (150 + 500) * 2), 32767);
  assert.equal(wav.readInt16LE(44 + (150 + 999) * 2), 0);
});
