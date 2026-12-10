import { createHash } from "node:crypto";
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

import type { EvidenceManifest, ReviewRecord, Verdict } from "../kit/model/records.ts";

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

function isRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * Narrow a parsed review.json once: every field the gate reads is checked for
 * its type, and a malformed record comes back as named problems instead of a
 * TypeError from a later dereference.
 */
function narrowReview(value: unknown): ReviewRecord | string[] {
  if (!isRecord(value)) return ["review: review.json is not a record object"];
  const problems: string[] = [];
  const text = (field: string): string => {
    const entry = value[field];
    if (typeof entry === "string" && entry.length > 0) return entry;
    problems.push(`review: review.json has no "${field}" string`);
    return "";
  };
  const sceneId = text("sceneId");
  const modelSha256 = text("modelSha256");
  const storySha256 = text("storySha256");
  const renderedSha256 = text("renderedSha256");
  const artifactSha256 = text("artifactSha256");
  const evidenceSha256 = text("evidenceSha256");

  const shots: ReviewRecord["shots"] = [];
  const shotsValue = value["shots"];
  if (!Array.isArray(shotsValue)) {
    problems.push('review: review.json has no "shots" array');
  } else {
    shotsValue.forEach((shot, index) => {
      if (!isRecord(shot) || typeof shot["file"] !== "string" || typeof shot["sha256"] !== "string") {
        problems.push(`review: review.json shot ${index} has no file and sha256 strings`);
        return;
      }
      shots.push({ file: shot["file"], sha256: shot["sha256"] });
    });
  }

  let verdict: Verdict | null = null;
  const verdictValue = value["verdict"];
  if (!isRecord(verdictValue)) {
    problems.push('review: review.json has no "verdict" object');
  } else {
    const status = verdictValue["status"];
    const summary = verdictValue["summary"];
    const findingsValue = verdictValue["findings"];
    if (status !== "pass" && status !== "fail") {
      problems.push('review: review.json verdict has no "status" of pass or fail');
    }
    if (typeof summary !== "string") {
      problems.push('review: review.json verdict has no "summary" string');
    }
    const findings: Verdict["findings"] = [];
    if (!Array.isArray(findingsValue)) {
      problems.push('review: review.json verdict has no "findings" array');
    } else {
      findingsValue.forEach((finding, index) => {
        if (
          !isRecord(finding) ||
          typeof finding["id"] !== "string" ||
          typeof finding["text"] !== "string" ||
          typeof finding["fixed"] !== "boolean"
        ) {
          problems.push(`review: review.json verdict finding ${index} has no id, text and fixed`);
          return;
        }
        const response = finding["response"];
        if (response !== undefined && typeof response !== "string") {
          problems.push(`review: review.json verdict finding ${index} has a non-string response`);
          return;
        }
        findings.push({
          id: finding["id"],
          text: finding["text"],
          fixed: finding["fixed"],
          ...(response === undefined ? {} : { response }),
        });
      });
    }
    if (status === "pass" || status === "fail") {
      verdict = { status, summary: typeof summary === "string" ? summary : "", findings };
    }
  }

  const builderValue = value["builder"];
  let builderAgent = "";
  if (
    !isRecord(builderValue) ||
    typeof builderValue["agent"] !== "string" ||
    builderValue["agent"].length === 0
  ) {
    problems.push('review: review.json has no non-empty "builder.agent" string');
  } else {
    builderAgent = builderValue["agent"];
  }

  const verifierValue = value["verifier"];
  let verifier: ReviewRecord["verifier"] = {
    agent: "",
    report: "",
    reportSha256: "",
    artifactSha256: "",
  };
  if (!isRecord(verifierValue)) {
    problems.push('review: review.json has no "verifier" object');
  } else {
    // Empty strings pass the type check and fail later: an empty agent ties
    // the builder, and an empty report names the root directory itself.
    const fields = ["agent", "report", "reportSha256", "artifactSha256"] as const;
    for (const field of fields) {
      const entry = verifierValue[field];
      if (typeof entry !== "string" || entry.length === 0) {
        problems.push(`review: review.json has no non-empty "verifier.${field}" string`);
      }
    }
    verifier = {
      agent: typeof verifierValue["agent"] === "string" ? verifierValue["agent"] : "",
      report: typeof verifierValue["report"] === "string" ? verifierValue["report"] : "",
      reportSha256: typeof verifierValue["reportSha256"] === "string" ? verifierValue["reportSha256"] : "",
      artifactSha256: typeof verifierValue["artifactSha256"] === "string" ? verifierValue["artifactSha256"] : "",
    };
  }

  if (verdict === null) return problems;
  if (problems.length > 0) return problems;
  return {
    sceneId,
    modelSha256,
    storySha256,
    renderedSha256,
    artifactSha256,
    evidenceSha256,
    shots,
    verdict,
    builder: { agent: builderAgent },
    verifier,
  };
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
  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(recordPath, "utf8"));
  } catch (error) {
    return [`review: review.json is not valid JSON (${String(error)})`];
  }
  const narrowed = narrowReview(parsed);
  if (Array.isArray(narrowed)) return narrowed;
  const record = narrowed;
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
    let report: Buffer;
    try {
      report = readFileSync(reportPath);
    } catch (error) {
      const reason = error instanceof Error ? error.message : String(error);
      return [...problems, `review: the verifier report ${record.verifier.report} cannot be read (${reason})`];
    }
    if (sha256(report) !== record.verifier.reportSha256) {
      problems.push("review: the verifier report hash is stale");
    }
    if (!report.toString("utf8").includes(inputs.artifactSha256)) {
      problems.push("review: the verifier report does not name the artifact");
    }
  }
  return problems;
}
