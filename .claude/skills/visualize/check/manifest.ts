import type { EvidenceManifest } from "../kit/model/records.ts";

/** Verify an evidence manifest against the artifact and the expected matrix. */
export function verifyManifest(
  manifest: EvidenceManifest,
  artifactSha256: string,
  expectedCells: number,
): string[] {
  const problems: string[] = [];
  if (manifest.artifactSha256 !== artifactSha256) {
    problems.push("evidence: artifact hash does not match the built page");
  }
  if (manifest.expectedCells !== expectedCells) {
    problems.push(`evidence: expected ${expectedCells} cells, manifest says ${manifest.expectedCells}`);
  }
  if (manifest.cells.length !== manifest.expectedCells) {
    problems.push(
      `evidence: captured ${manifest.cells.length} of ${manifest.expectedCells} cells`,
    );
  }
  if (manifest.requests.length === 0) {
    problems.push("evidence: no requests were recorded, so the network assertion saw nothing");
  }
  for (const url of manifest.requests) {
    if (!/^(file|data|blob):/.test(url)) problems.push(`evidence: non-file request ${url}`);
  }
  for (const violation of manifest.cspViolations) {
    problems.push(`evidence: CSP violation ${violation}`);
  }
  for (const error of manifest.consoleErrors) {
    problems.push(`evidence: console error ${error}`);
  }
  if (manifest.axe.violations > 0) {
    problems.push(`evidence: ${manifest.axe.violations} axe violations`);
  }
  if (!manifest.keyboard.passed) problems.push("evidence: keyboard navigation failed");
  if (!manifest.reducedMotion.passed) problems.push("evidence: reduced motion failed");
  if (!manifest.modeSwitch.passed) problems.push("evidence: mode switch lost state");
  if (!manifest.voiceLed.passed) problems.push("evidence: voice-led focus failed");
  if (!manifest.domMatches.passed) problems.push("evidence: page text differs from the rendered text");
  if (!manifest.telemetry.passed) problems.push("evidence: telemetry did not update");
  if (!manifest.challenge.passed) problems.push("evidence: challenge did not verify");
  if (!manifest.touch.passed || manifest.touch.matched === 0) {
    problems.push("evidence: touch targets failed");
  }
  if (!manifest.callouts.passed) {
    const detail = manifest.callouts.problems.slice(0, 3).join("; ");
    problems.push(`evidence: callout budget or separation failed${detail.length > 0 ? ` (${detail})` : ""}`);
  }
  return problems;
}
