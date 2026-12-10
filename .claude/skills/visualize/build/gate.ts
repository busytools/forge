import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

import { verifyReview } from "../audit/review.ts";
import { verifyManifest } from "../check/manifest.ts";
import type { EvidenceManifest } from "../kit/model/records.ts";
import type { Rendered } from "../kit/model/types.ts";
import { sha256 } from "./artifact.ts";
import { buildPage } from "./build.ts";

export interface GateResult {
  problems: string[];
  artifactSha256: string;
  cells: number;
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
  const variants = rendered.variants.length;
  const modes = rendered.modes.length;
  const stepCount = variants === 0 ? 0 : rendered.steps.length / variants;
  const expectedCells = 2 * 2 * variants * modes * stepCount;

  const evidencePath = join(rootAbs, "evidence.json");
  if (!existsSync(evidencePath)) {
    return {
      problems: ["gate: evidence.json is missing; run the check first"],
      artifactSha256: built.artifactSha256,
      cells: 0,
    };
  }
  const evidence = JSON.parse(readFileSync(evidencePath, "utf8")) as EvidenceManifest;
  const problems = verifyManifest(evidence, built.artifactSha256, expectedCells);
  for (const cell of evidence.cells) {
    const shotPath = join(rootAbs, "shots", cell.file);
    if (!existsSync(shotPath)) {
      problems.push(`gate: shot ${cell.file} is missing`);
    } else if (sha256(readFileSync(shotPath)) !== cell.shotSha256) {
      problems.push(`gate: shot ${cell.file} hash is stale`);
    }
  }

  const modelPath = existsSync(join(rootAbs, "model.ts"))
    ? join(rootAbs, "model.ts")
    : join(rootAbs, "explanation.ts");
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
  return { problems, artifactSha256: built.artifactSha256, cells: evidence.cells.length };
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
