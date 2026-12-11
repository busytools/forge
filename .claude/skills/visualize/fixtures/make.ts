/**
 * The content fixtures: one minimal explanation, plus one named override per
 * planted fault. `makeExplanation(name)` builds it in memory for the fault
 * suite; `writeFixture(name)` writes it into fixtures/.gen/<name>/ as an
 * example root a build can consume. The stub voice clips are 0.5 s of
 * silence, so a build that needs voice.json can run without the TTS model.
 *
 * This module is browser-safe on purpose: the generated explanation.ts
 * imports it, so nothing here may statically import a node builtin. The
 * writing side reaches node:fs and node:crypto through process.getBuiltinModule
 * inside the functions that need them.
 */
import type {
  Explanation,
  Mode,
  Params,
  SceneController,
  SceneManifest,
  SceneModule,
  Sim,
  Step,
  Story,
} from "../kit/model/types.ts";
import type { ClipManifest } from "../kit/model/records.ts";
import { fact } from "../kit/model/facts.ts";
import { renderText } from "../kit/model/slots.ts";
import { spokenText } from "../kit/model/spoken.ts";
import { formatFact } from "../kit/model/units.ts";

export const FIXTURE_NAMES = [
  "clean",
  "modes-mismatch",
  "impure-clock",
  "dangling-slot",
  "narration-80-vs-55",
  "unit-swap",
  "bare-number",
  "claim-on-wrong-step",
  "claim-false-in-variant",
  "rounded-shares",
  "three-core-topics",
  "silent-deferral",
  "missing-source",
  "always-true-challenge",
] as const;

export type FixtureName = (typeof FIXTURE_NAMES)[number];

const STEP1_NARRATION =
  "The composer sends one frame. [Each call adds one frame|frames] over {calls}, " +
  "so the turn carries {frames}. A {pad} gap separates the frames.";

const STEP2_NARRATION =
  "The result frame returns after {roundTrips} round trips, each costing {latency}, " +
  "within a fixed budget of 100 calls. Each frame is capped at 1000 tokens. " +
  "Of the {frames}, {readShare} read, {parseShare} parse, and {writeShare} write: " +
  "{readShare} + {parseShare} + {writeShare} = 100%.";

function stubScene(primitive: string): SceneModule {
  return {
    PRIMITIVES: [primitive],
    mount(canvas): SceneController {
      // The fixture's scene draws one primitive of its own: a clean page has
      // to be one a real capture draws something on, so `drawn()` reporting
      // one is true of the mark painted here.
      const width = Math.max(1, canvas.clientWidth || window.innerWidth);
      const height = Math.max(1, canvas.clientHeight || window.innerHeight);
      canvas.width = width;
      canvas.height = height;
      const ctx = canvas.getContext("2d");
      let reveal: string[] | null = null;
      let camera = "front";
      // The mark follows the camera the scene was handed, so a step whose
      // camera target differs paints a different frame; that is the stub's
      // stand-in for an engine's eased camera move.
      const paint = (): void => {
        if (ctx === null) return;
        ctx.clearRect(0, 0, width, height);
        ctx.fillStyle = "#8a6d3b";
        const offset = camera === "front" ? 0 : width * 0.12;
        ctx.fillRect(width * 0.42 + offset, height * 0.42, width * 0.16, height * 0.16);
      };
      paint();
      return {
        setFocus() {},
        setReveal(ids) {
          reveal = ids;
        },
        setCamera(preset) {
          camera = preset;
          paint();
        },
        resetCamera() {
          camera = "front";
          paint();
        },
        setTheme() {},
        resize() {},
        getCalloutPos() {
          return null;
        },
        update() {},
        dispose() {},
        appliedTarget() {
          return { reveal, camera };
        },
        drawn() {
          return 1;
        },
      };
    },
  };
}

function baseModel(params: Params, _variant: string): Sim {
  const calls = params["calls"] ?? 0;
  return {
    calls: { value: calls, unit: "calls" },
    frames: { value: calls + 2, unit: "frames" },
    roundTrips: { value: calls + 1, unit: "count" },
    latency: { value: 55, unit: "ms", precision: 0 },
    pad: { value: 55, unit: "mm", precision: 0 },
    readShare: { value: 40, unit: "%" },
    parseShare: { value: 35, unit: "%" },
    writeShare: { value: 25, unit: "%" },
    totalShare: { value: 100, unit: "%" },
  };
}

type Topic = Story["coverage"]["topics"][number];
type Claim = Story["claims"][number];

/**
 * The minimal explanation: two steps, two variants, both modes with trivial
 * scenes, four core topics, one claim, one challenge, a source value, an
 * allow value. The named fault mutates exactly the piece its check reads.
 */
export function makeExplanation(name: FixtureName): Explanation {
  const claim: Claim = {
    text: "Each call adds one frame",
    step: 1,
    test: (sim) => fact(sim, "frames").value - fact(sim, "calls").value === 2,
  };

  const tryOut: NonNullable<Step["tryOut"]> = {
    prompt: "Can you reach the highest frame count?",
    check: (sim) => fact(sim, "frames").value >= 8,
    success: "You made {frames}.",
    reachable: [{ calls: 6 }],
  };

  const step1: Step = {
    step: 1,
    tab: null,
    title: "The composer",
    narration: STEP1_NARRATION,
    focus: ["composer"],
    camera: { preset: "front" },
    callouts: [{ target: "composer", label: "the composer" }],
  };

  const step2: Step = {
    step: 2,
    tab: null,
    title: "The result frame",
    narration: STEP2_NARRATION,
    focus: ["result"],
    camera: { preset: "top" },
    callouts: [{ target: "result", label: "the result frame" }],
    tryOut,
  };

  const sessionTopic: Topic = { topic: "the session", where: "step:2" };
  const boardTopic: Topic = { topic: "the board", where: "challenge" };

  const story: Story = {
    title: "One turn",
    about:
      "A quick look at how one turn travels through the session, from the composer " +
      "to the result frame and the board.",
    sceneId: "fixture",
    modes: ["2d", "3d"],
    variants: [
      { name: "quick", label: "A quick turn", defaults: { calls: 2 } },
      { name: "slow", label: "A tool-heavy turn", defaults: { calls: 5 } },
    ],
    controls: [{ id: "calls", label: "Tool calls", min: 0, max: 8, step: 1 }],
    telemetry: [
      { id: "frames", label: "frames", format: (sim) => formatFact(fact(sim, "frames"), "unit") },
      { id: "calls", label: "calls", format: (sim) => formatFact(fact(sim, "calls"), "unit") },
    ],
    steps: [step1, step2],
    claims: [claim],
    coverage: {
      source: "forge architecture notes",
      topics: [
        { topic: "the composer", where: "step:1" },
        sessionTopic,
        { topic: "the result frame", where: "step:2" },
        boardTopic,
      ],
    },
    sources: [
      {
        id: "wire-budget",
        label: "forge wire frame budget notes",
        url: "https://example.com/wire",
        value: { value: 1000, unit: "tokens" },
      },
      { id: "pcm", label: "PCM sample rate reference" },
    ],
    illustrative: [],
    allow: [{ value: 100, unit: "calls", why: "the fixed call budget used in the example" }],
  };

  let simModel: Explanation["simModel"] = baseModel;
  let scenes: Partial<Record<Mode, SceneModule>> = {
    "2d": stubScene("strip"),
    "3d": stubScene("nodeBlock"),
  };

  switch (name) {
    case "clean":
      break;
    case "modes-mismatch":
      scenes = { "2d": stubScene("strip") };
      break;
    case "impure-clock":
      simModel = (params, variant) => ({
        ...baseModel(params, variant),
        clock: { value: Date.now() % 1000, unit: "count" },
      });
      break;
    case "dangling-slot":
      step1.narration = `${STEP1_NARRATION} The {missingPath} waits.`;
      break;
    case "narration-80-vs-55":
      step2.narration = STEP2_NARRATION.replace("{latency}", "80 ms");
      break;
    case "unit-swap":
      step1.narration = STEP1_NARRATION.replace("{pad}", "55 m");
      break;
    case "bare-number":
      step2.narration = `${STEP2_NARRATION} The trace holds 37 spans.`;
      break;
    case "claim-on-wrong-step":
      claim.step = 2;
      break;
    case "claim-false-in-variant":
      claim.test = (sim) => fact(sim, "calls").value > 3;
      break;
    case "rounded-shares":
      step2.narration = STEP2_NARRATION.replace("= 100%", "= 90%");
      break;
    case "three-core-topics":
      boardTopic.core = false;
      break;
    case "silent-deferral":
      sessionTopic.where = "deferred";
      delete sessionTopic.why;
      story.about = "A quick look at one turn.";
      break;
    case "missing-source":
      story.sources = story.sources.filter((source) => source.id !== "wire-budget");
      break;
    case "always-true-challenge":
      tryOut.check = () => true;
      break;
  }

  return { simModel, story, scenes };
}

/**
 * The Node-safe scene claim for one fixture: the modes it draws and the kit
 * primitives each mode names, without importing a drawing engine.
 */
export function sceneManifest(name: FixtureName): SceneManifest {
  const { scenes } = makeExplanation(name);
  const modes: SceneManifest["modes"] = {};
  for (const [mode, scene] of Object.entries(scenes ?? {})) {
    if (scene === undefined) continue;
    modes[mode as Mode] = { primitives: [...scene.PRIMITIVES] };
  }
  return { modes };
}

/** One 0.5 s silent 16 kHz mono WAV, base64. */
function silentWav(durationMs: number): string {
  const rate = 16000;
  const samples = Math.round((durationMs / 1000) * rate);
  const dataBytes = samples * 2;
  const buffer = Buffer.alloc(44 + dataBytes);
  buffer.write("RIFF", 0, "ascii");
  buffer.writeUInt32LE(36 + dataBytes, 4);
  buffer.write("WAVE", 8, "ascii");
  buffer.write("fmt ", 12, "ascii");
  buffer.writeUInt32LE(16, 16);
  buffer.writeUInt16LE(1, 20);
  buffer.writeUInt16LE(1, 22);
  buffer.writeUInt32LE(rate, 24);
  buffer.writeUInt32LE(rate * 2, 28);
  buffer.writeUInt16LE(2, 32);
  buffer.writeUInt16LE(16, 34);
  buffer.write("data", 36, "ascii");
  buffer.writeUInt32LE(dataBytes, 40);
  return buffer.toString("base64");
}

function clipsFor(explanation: Explanation, audio: string): ClipManifest["variants"] {
  const crypto = process.getBuiltinModule("node:crypto");
  const variants: ClipManifest["variants"] = {};
  for (const variant of explanation.story.variants) {
    const clips: ClipManifest["variants"][string] = [];
    for (const step of explanation.story.steps) {
      const params: Params = { ...variant.defaults, ...step.params };
      const sim = explanation.simModel({ ...params }, variant.name, step.at ?? 0);
      const narration = renderText(step.narration, sim).text;
      const spoken = spokenText(narration, {});
      clips.push({
        step: step.step,
        textSha256: crypto.createHash("sha256").update(spoken).digest("hex"),
        durationMs: 500,
        type: "audio/wav",
        audio,
      });
    }
    variants[variant.name] = clips;
  }
  return variants;
}

/**
 * A stub clip manifest for an explanation, keyed by variant and step. A
 * fault whose narration cannot render (a dangling slot, a silent deferral)
 * falls back to the clean fixture's clips; those folders exist only so the
 * fault suite has a named root.
 */
export function voiceManifestFor(explanation: Explanation): ClipManifest {
  const audio = silentWav(500);
  const manifest: ClipManifest = {
    voice: "af_heart",
    model: "fixture-silence",
    // A stub identity: the final build requires one, and the gate compares
    // the record against it, but no fixture is a real Kokoro synthesis.
    revision: "fixture-revision",
    modelFiles: [{ path: "fixture/model_quantized.onnx", sha256: "f".repeat(64) }],
    variants: {},
  };
  try {
    manifest.variants = clipsFor(explanation, audio);
  } catch {
    manifest.variants = clipsFor(makeExplanation("clean"), audio);
  }
  return manifest;
}

/** The stub clip manifest for one named fixture. */
export function voiceManifest(name: FixtureName): ClipManifest {
  return voiceManifestFor(makeExplanation(name));
}

/**
 * Write one fixture into fixtures/.gen/<name>/: explanation.ts, voice.json
 * and the Node-safe scene manifest the build validates against.
 */
export function writeFixture(name: FixtureName): string {
  const fs = process.getBuiltinModule("node:fs");
  const dir = new URL(`.gen/${name}/`, import.meta.url);
  fs.mkdirSync(dir, { recursive: true });
  const source = [
    "// Generated by fixtures/make.ts; regenerate with npm run faults.",
    'import { makeExplanation } from "../../make.ts";',
    "",
    `export default makeExplanation(${JSON.stringify(name)});`,
    "",
  ].join("\n");
  const manifest = [
    "// Generated by fixtures/make.ts; regenerate with npm run faults.",
    'import { sceneManifest } from "../../make.ts";',
    "",
    `export default sceneManifest(${JSON.stringify(name)});`,
    "",
  ].join("\n");
  fs.writeFileSync(new URL("explanation.ts", dir), source);
  fs.writeFileSync(new URL("scene-manifest.ts", dir), manifest);
  fs.writeFileSync(new URL("voice.json", dir), JSON.stringify(voiceManifest(name), null, 2));
  return dir.pathname;
}
