import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { createRequire } from "node:module";
import { join } from "node:path";

import { runContentAudit } from "../audit/index.ts";
import { purity, renderExplanation, spokenText } from "../kit/model/index.ts";
import type { ClipManifest, ModelFile, VoiceIdentity } from "../kit/model/records.ts";
import type { Explanation, ExplanationSpec, Rendered, SceneManifest } from "../kit/model/types.ts";
import { readLexicon } from "../voice/lexicon.ts";

export interface Prepared {
  rendered: Rendered;
  clips: ClipManifest | null;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * Load a root's Node-safe scene manifest: which modes it declares and the kit
 * primitives each mode names. The module is plain data, so a Node build can
 * read it without loading the drawing engines.
 */
function loadSceneManifest(root: string): SceneManifest {
  const path = join(root, "scene-manifest.ts");
  if (!existsSync(path)) {
    throw new Error(
      `scene manifest: ${path} does not exist; every root declares its modes and primitives in scene-manifest.ts`,
    );
  }
  const require = createRequire(import.meta.url);
  const loaded = require(path) as { default?: unknown } | undefined;
  const value: unknown = isRecord(loaded) && "default" in loaded ? loaded["default"] : loaded;
  if (!isRecord(value) || !isRecord(value["modes"])) {
    throw new Error(`scene manifest: ${path} does not export { modes }`);
  }
  const modes: SceneManifest["modes"] = {};
  for (const [mode, scene] of Object.entries(value["modes"])) {
    if (!isRecord(scene) || !Array.isArray(scene["primitives"])) {
      throw new Error(`scene manifest: ${path} mode "${mode}" has no primitives array`);
    }
    const primitives = scene["primitives"];
    if (!primitives.every((entry) => typeof entry === "string")) {
      throw new Error(`scene manifest: ${path} mode "${mode}" has a non-string primitive`);
    }
    modes[mode as keyof SceneManifest["modes"]] = { primitives: [...primitives] };
  }
  return { modes };
}

/**
 * Narrow a parsed voice.json once: a truncated or hand-edited manifest comes
 * back as a named problem instead of a TypeError from a later dereference.
 */
export function parseClipManifest(text: string, path: string): ClipManifest {
  let parsed: unknown;
  try {
    parsed = JSON.parse(text);
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    throw new Error(`voice: ${path} is not valid JSON (${reason})`);
  }
  if (!isRecord(parsed)) {
    throw new Error(`voice: ${path} is not a clip manifest: the record is not an object`);
  }
  if (typeof parsed["voice"] !== "string" || typeof parsed["model"] !== "string") {
    throw new Error(`voice: ${path} is not a clip manifest: voice and model are missing`);
  }
  const variantsValue = parsed["variants"];
  if (!isRecord(variantsValue)) {
    throw new Error(`voice: ${path} is not a clip manifest: variants is not an object`);
  }
  let revision: string | undefined;
  if (parsed["revision"] !== undefined) {
    if (typeof parsed["revision"] !== "string" || parsed["revision"].length === 0) {
      throw new Error(`voice: ${path} is not a clip manifest: revision is not a non-empty string`);
    }
    revision = parsed["revision"];
  }
  let modelFiles: ModelFile[] | undefined;
  if (parsed["modelFiles"] !== undefined) {
    const filesValue = parsed["modelFiles"];
    if (!Array.isArray(filesValue)) {
      throw new Error(`voice: ${path} is not a clip manifest: modelFiles is not an array`);
    }
    modelFiles = filesValue.map((fileValue, index) => {
      if (
        !isRecord(fileValue) ||
        typeof fileValue["path"] !== "string" ||
        fileValue["path"].length === 0 ||
        typeof fileValue["sha256"] !== "string" ||
        fileValue["sha256"].length === 0
      ) {
        throw new Error(
          `voice: ${path} is not a clip manifest: modelFiles entry ${index} is not a path and sha256`,
        );
      }
      return { path: fileValue["path"], sha256: fileValue["sha256"] };
    });
  }
  const variants: ClipManifest["variants"] = {};
  for (const [variant, clipsValue] of Object.entries(variantsValue)) {
    if (!Array.isArray(clipsValue)) {
      throw new Error(`voice: ${path} is not a clip manifest: variant "${variant}" is not a clip list`);
    }
    const clips: ClipManifest["variants"][string] = [];
    clipsValue.forEach((clipValue, index) => {
      if (
        !isRecord(clipValue) ||
        typeof clipValue["step"] !== "number" ||
        !Number.isFinite(clipValue["step"]) ||
        typeof clipValue["textSha256"] !== "string" ||
        typeof clipValue["durationMs"] !== "number" ||
        typeof clipValue["type"] !== "string" ||
        typeof clipValue["audio"] !== "string"
      ) {
        throw new Error(
          `voice: ${path} is not a clip manifest: variant "${variant}" clip ${index} is missing a field`,
        );
      }
      clips.push({
        step: clipValue["step"],
        textSha256: clipValue["textSha256"],
        durationMs: clipValue["durationMs"],
        type: clipValue["type"],
        audio: clipValue["audio"],
      });
    });
    variants[variant] = clips;
  }
  return {
    voice: parsed["voice"],
    model: parsed["model"],
    ...(revision === undefined ? {} : { revision }),
    ...(modelFiles === undefined ? {} : { modelFiles }),
    variants,
  };
}

/**
 * The voice identity a clip manifest must carry on a final build: which
 * revision of the model was loaded and the hash of every file the load read.
 * A draft tolerates their absence; a final build and the gate do not, because
 * the review record binds the clips to the weights that made them.
 */
export function voiceIdentity(clips: ClipManifest, path: string): VoiceIdentity | string[] {
  const problems: string[] = [];
  if (clips.revision === undefined || clips.revision.length === 0) {
    problems.push(`voice: ${path} records no model revision; rerun node voice/voice.ts`);
  }
  if (clips.modelFiles === undefined || clips.modelFiles.length === 0) {
    problems.push(`voice: ${path} records no model file hashes; rerun node voice/voice.ts`);
  }
  if (problems.length > 0 || clips.revision === undefined || clips.modelFiles === undefined) {
    return problems;
  }
  return {
    voice: clips.voice,
    model: clips.model,
    revision: clips.revision,
    modelFiles: clips.modelFiles,
  };
}

/**
 * Resolve the explanation against its scene manifest and its own scenes,
 * refuse an impure model or a bad content audit by name, and load the voice
 * manifest. A draft build tolerates a missing manifest and does not verify
 * it; the final build requires a clip for every step and variant, with the
 * spoken text matching the recorded hash.
 */
export function prepare(root: string, spec: ExplanationSpec, draft: boolean): Prepared {
  const embedded = (spec as ExplanationSpec & { scenes?: Explanation["scenes"] }).scenes;
  const manifest = loadSceneManifest(root);
  const rendered = renderExplanation(
    embedded === undefined ? spec : { ...spec, scenes: embedded },
    manifest,
  );
  const impure = purity(spec);
  if (impure.length > 0) {
    throw new Error(`purity check failed:\n${impure.join("\n")}`);
  }
  const problems = runContentAudit(spec, rendered);
  if (problems.length > 0) {
    throw new Error(`content audit failed:\n${problems.join("\n")}`);
  }
  const voicePath = join(root, "voice.json");
  let clips = existsSync(voicePath)
    ? parseClipManifest(readFileSync(voicePath, "utf8"), voicePath)
    : null;
  if (clips === null && !draft) {
    throw new Error(`final build requires ${voicePath}`);
  }
  if (clips !== null && !draft) {
    if (process.env["VIZ_FAULT"] === "missing-clip") {
      const variant = Object.keys(clips.variants)[0];
      if (variant !== undefined) clips.variants[variant]?.pop();
    }
    verifyClips(root, rendered, clips);
    const identity = voiceIdentity(clips, voicePath);
    if (Array.isArray(identity)) {
      throw new Error(`voice check failed:\n${identity.join("\n")}`);
    }
  }
  return { rendered, clips };
}

function verifyClips(root: string, rendered: Rendered, clips: ClipManifest): void {
  // The same reader the voice used to build the clips, so a hand-edited
  // lexicon fails the build by name instead of silently changing the text.
  const lexicon = readLexicon(join(root, "lexicon.json"));
  const problems: string[] = [];
  for (const step of rendered.steps) {
    const clip = clips.variants[step.variant]?.find((candidate) => candidate.step === step.step);
    if (clip === undefined) {
      problems.push(`missing clip for step ${step.step} variant ${step.variant}`);
      continue;
    }
    const spoken = spokenText(step.texts.narration, lexicon);
    const hash = createHash("sha256").update(spoken).digest("hex");
    if (hash !== clip.textSha256) {
      problems.push(`clip text mismatch for step ${step.step} variant ${step.variant}`);
    }
  }
  if (problems.length > 0) {
    throw new Error(`voice check failed:\n${problems.join("\n")}`);
  }
}
