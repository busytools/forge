import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

import type { EvidenceManifest, ReviewRecord } from "../kit/model/records.ts";

export interface ReviewInputs {
  root: string;
  sceneId: string;
  modelSha256: string;
  storySha256: string;
  renderedSha256: string;
  artifactSha256: string;
  evidence: EvidenceManifest;
}

function sha256(data: string | Buffer): string {
  return createHash("sha256").update(data).digest("hex");
}

/**
 * Verify the review record against the current build and evidence. The
 * record is written by a fresh verifier subagent, not the builder; the gate
 * checks the hashes, the verdict, the closed findings, the report and that
 * the two agent ids differ.
 */
export function verifyReview(inputs: ReviewInputs): string[] {
  const recordPath = join(inputs.root, "review.json");
  if (!existsSync(recordPath)) return ["review: review.json is missing"];
  let record: ReviewRecord;
  try {
    record = JSON.parse(readFileSync(recordPath, "utf8")) as ReviewRecord;
  } catch (error) {
    return [`review: review.json is not valid JSON (${String(error)})`];
  }
  const problems: string[] = [];
  if (record.sceneId !== inputs.sceneId) problems.push("review: sceneId does not match");
  if (record.modelSha256 !== inputs.modelSha256) problems.push("review: model hash is stale");
  if (record.storySha256 !== inputs.storySha256) problems.push("review: story hash is stale");
  if (record.renderedSha256 !== inputs.renderedSha256) problems.push("review: rendered hash is stale");
  if (record.artifactSha256 !== inputs.artifactSha256) problems.push("review: artifact hash is stale");
  const evidencePath = join(inputs.root, "evidence.json");
  if (!existsSync(evidencePath)) {
    problems.push("review: evidence.json is missing");
  } else if (record.evidenceSha256 !== sha256(readFileSync(evidencePath))) {
    problems.push("review: evidence hash is stale");
  }
  const expectedShots = inputs.evidence.cells
    .map((cell) => ({ file: cell.file, sha256: cell.shotSha256 }))
    .sort((a, b) => a.file.localeCompare(b.file));
  const recordedShots = [...record.shots].sort((a, b) => a.file.localeCompare(b.file));
  if (JSON.stringify(recordedShots) !== JSON.stringify(expectedShots)) {
    problems.push("review: the recorded shots do not match the evidence");
  }
  if (record.verdict.status !== "pass") {
    problems.push(`review: the verdict is ${record.verdict.status}`);
  }
  for (const finding of record.verdict.findings) {
    if (!finding.fixed && (finding.response === undefined || finding.response.trim().length === 0)) {
      problems.push(`review: finding ${finding.id} is open`);
    }
  }
  if (record.builder.agent === record.verifier.agent) {
    problems.push("review: the verifier is the builder");
  }
  if (record.verifier.artifactSha256 !== inputs.artifactSha256) {
    problems.push("review: the verifier read a different artifact");
  }
  const reportPath = join(inputs.root, record.verifier.report);
  if (!existsSync(reportPath)) {
    problems.push("review: the verifier report is missing");
  } else {
    const report = readFileSync(reportPath);
    if (sha256(report) !== record.verifier.reportSha256) {
      problems.push("review: the verifier report hash is stale");
    }
    if (!report.toString("utf8").includes(inputs.artifactSha256)) {
      problems.push("review: the verifier report does not name the artifact");
    }
  }
  return problems;
}
