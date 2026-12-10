import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

import { runContentAudit } from "../audit/index.ts";
import { renderExplanation, spokenText } from "../kit/model/index.ts";
import type { ClipManifest } from "../kit/model/records.ts";
import type { ExplanationSpec, Rendered } from "../kit/model/types.ts";

export interface Prepared {
  rendered: Rendered;
  clips: ClipManifest | null;
}

/**
 * Resolve the explanation, refuse a bad content audit, and load the voice
 * manifest. A draft build tolerates a missing manifest and does not verify
 * it; the final build requires a clip for every step and variant, with the
 * spoken text matching the recorded hash.
 */
export function prepare(root: string, spec: ExplanationSpec, draft: boolean): Prepared {
  const rendered = renderExplanation(spec);
  const problems = runContentAudit(spec, rendered);
  if (problems.length > 0) {
    throw new Error(`content audit failed:\n${problems.join("\n")}`);
  }
  const voicePath = join(root, "voice.json");
  let clips = existsSync(voicePath)
    ? (JSON.parse(readFileSync(voicePath, "utf8")) as ClipManifest)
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
  }
  return { rendered, clips };
}

function verifyClips(root: string, rendered: Rendered, clips: ClipManifest): void {
  const lexiconPath = join(root, "lexicon.json");
  const lexicon = existsSync(lexiconPath)
    ? (JSON.parse(readFileSync(lexiconPath, "utf8")) as Record<string, string>)
    : {};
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
