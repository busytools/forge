import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

import { verifyReview } from "../audit/review.ts";
import {
  EVIDENCE_THEMES,
  EVIDENCE_WIDTHS,
  narrowEvidence,
  verifyManifest,
} from "../check/manifest.ts";
import type { EvidenceManifest, VoiceIdentity } from "../kit/model/records.ts";
import type { Rendered } from "../kit/model/types.ts";
import { sha256 } from "./artifact.ts";
import { buildPage } from "./build.ts";
import { parseClipManifest, voiceIdentity } from "./rendered.ts";

export interface GateResult {
  problems: string[];
  artifactSha256: string;
  cells: number;
}

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function sameStrings(left: string[], right: string[]): boolean {
  return left.length === right.length && left.every((value, index) => value === right[index]);
}

/**
 * Compare the record's voice identity with the root's voice.json. The record
 * is optional here only so this check can run beside the audit's reader; the
 * gate requires the block, since a verdict that does not name the weights the
 * clips were made with is a verdict about a different voice.
 */
function verifyVoiceRecord(root: string, voice: VoiceIdentity): string[] {
  const path = join(root, "review.json");
  if (!existsSync(path)) return [];
  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(path, "utf8"));
  } catch {
    return [];
  }
  if (!isRecord(parsed)) return [];
  const block = parsed["voice"];
  if (!isRecord(block)) {
    return [
      'review: the record carries no "voice" identity; copy {voice, model, revision, modelFiles} from voice.json',
    ];
  }
  const problems: string[] = [];
  if (block["voice"] !== voice.voice || block["model"] !== voice.model) {
    problems.push("review: the voice identity is stale");
  }
  if (block["revision"] !== voice.revision) {
    problems.push("review: the voice revision is stale");
  }
  const filesValue = block["modelFiles"];
  if (!Array.isArray(filesValue)) {
    problems.push('review: the record has no "voice.modelFiles" array');
    return problems;
  }
  const files: { path: string; sha256: string }[] = [];
  for (const [index, file] of filesValue.entries()) {
    if (
      !isRecord(file) ||
      typeof file["path"] !== "string" ||
      typeof file["sha256"] !== "string"
    ) {
      problems.push(`review: the record's voice.modelFiles entry ${index} is not a path and sha256`);
    } else {
      files.push({ path: file["path"], sha256: file["sha256"] });
    }
  }
  const expected = [...voice.modelFiles]
    .map((file) => `${file.path} ${file.sha256}`)
    .sort();
  const recorded = files.map((file) => `${file.path} ${file.sha256}`).sort();
  if (!sameStrings(expected, recorded)) {
    problems.push("review: the voice model files are stale");
  }
  return problems;
}

/**
 * The gate: a final build, the recorded evidence against the artifact, and
 * the verifier's record against all of it. The browser is not re-run; the
 * recorded shots are checked by hash.
 */
export async function runGate(skillRoot: string, rootArg: string): Promise<GateResult> {
  const built = await buildPage(skillRoot, rootArg, false);
  const rootAbs = resolve(skillRoot, rootArg);
  const dist = join(skillRoot, "dist");
  mkdirSync(dist, { recursive: true });
  writeFileSync(join(dist, `${built.name}.html`), built.html);
  writeFileSync(join(dist, `${built.name}.rendered.json`), built.renderedJson);

  const rendered = JSON.parse(built.renderedJson) as Rendered;
  const variants = rendered.variants;
  const modes = rendered.modes;
  const stepCount = variants.length === 0 ? 0 : rendered.steps.length / variants.length;
  const steps = [...new Set(rendered.steps.map((step) => step.step))];
  const expectedCells =
    EVIDENCE_WIDTHS.length * EVIDENCE_THEMES.length * variants.length * modes.length * stepCount;

  const problems: string[] = [];
  const evidencePath = join(rootAbs, "evidence.json");
  let evidence: EvidenceManifest | null = null;
  if (!existsSync(evidencePath)) {
    problems.push("gate: evidence.json is missing; run the check first");
  } else {
    let parsed: unknown;
    try {
      parsed = JSON.parse(readFileSync(evidencePath, "utf8"));
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      problems.push(`evidence: evidence.json is not valid JSON (${reason})`);
    }
    if (parsed !== undefined) {
      const narrowed = narrowEvidence(parsed);
      if (Array.isArray(narrowed)) {
        problems.push(...narrowed);
      } else {
        evidence = narrowed;
      }
    }
  }

  if (evidence !== null) {
    problems.push(...verifyManifest(evidence, built.artifactSha256, expectedCells));
    if (
      !sameStrings(evidence.matrix.variants, variants) ||
      !sameStrings(evidence.matrix.modes, modes) ||
      !sameStrings(evidence.matrix.steps.map(String), steps.map(String)) ||
      !sameStrings(evidence.matrix.widths.map(String), EVIDENCE_WIDTHS.map(String)) ||
      !sameStrings(evidence.matrix.themes, [...EVIDENCE_THEMES])
    ) {
      problems.push("gate: the evidence matrix does not match the build's variants, modes and steps");
    }
    for (const cell of evidence.cells) {
      const shotPath = join(rootAbs, "shots", cell.file);
      if (!existsSync(shotPath)) {
        problems.push(`gate: shot ${cell.file} is missing`);
      } else if (sha256(readFileSync(shotPath)) !== cell.shotSha256) {
        problems.push(`gate: shot ${cell.file} hash is stale`);
      }
    }
  }

  const voicePath = join(rootAbs, "voice.json");
  let voice: VoiceIdentity | null = null;
  if (!existsSync(voicePath)) {
    problems.push("gate: voice.json is missing; run the voice step first");
  } else {
    try {
      const clips = parseClipManifest(readFileSync(voicePath, "utf8"), voicePath);
      const identity = voiceIdentity(clips, voicePath);
      if (Array.isArray(identity)) {
        problems.push(...identity.map((problem) => `gate: ${problem}`));
      } else {
        voice = identity;
      }
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      problems.push(`gate: ${reason}`);
    }
  }

  const modelPath = existsSync(join(rootAbs, "model.ts"))
    ? join(rootAbs, "model.ts")
    : join(rootAbs, "explanation.ts");
  if (evidence !== null) {
    problems.push(
      ...verifyReview({
        root: rootAbs,
        sceneId: built.name,
        modelSha256: sha256(readFileSync(modelPath)),
        storySha256: sha256(readFileSync(join(rootAbs, "explanation.ts"))),
        renderedSha256: sha256(built.renderedJson),
        artifactSha256: built.artifactSha256,
        evidence,
      }),
    );
  }
  if (voice !== null) {
    problems.push(...verifyVoiceRecord(rootAbs, voice));
  }
  return { problems, artifactSha256: built.artifactSha256, cells: evidence?.cells.length ?? 0 };
}

async function main(): Promise<void> {
  const skillRoot = resolve(import.meta.dirname, "..");
  const rootArg = process.argv[2];
  if (rootArg === undefined) throw new Error("usage: node build/gate.ts <root>");
  const result = await runGate(skillRoot, rootArg);
  for (const problem of result.problems) console.log(problem);
  if (result.problems.length > 0) {
    console.log(`gate: FAIL (${result.problems.length} problems)`);
    process.exitCode = 1;
    return;
  }
  console.log(`gate: PASS (${result.cells} cells, sha256 ${result.artifactSha256.slice(0, 12)})`);
}

if (process.argv[1] !== undefined && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((error: unknown) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
