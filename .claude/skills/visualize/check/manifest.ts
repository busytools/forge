import type { EvidenceManifest } from "../kit/model/records.ts";

/**
 * Verify an evidence manifest against the artifact and the expected matrix.
 * Every detector the check records is asserted here; the one-file rule is
 * that a request is either the page itself or an inline `data:`/`blob:` URL,
 * so a sibling asset can never stand in for an inlined one.
 */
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
  if (manifest.pageUrl.length === 0) {
    problems.push("evidence: the manifest records no page URL");
  }
  if (manifest.requests.length === 0) {
    problems.push("evidence: no requests were recorded, so the network assertion saw nothing");
  }
  for (const url of manifest.requests) {
    if (/^(data|blob):/.test(url)) continue;
    // A fragment on the page's own URL is a same-document navigation, not a
    // second file: the director rewrites the hash on every step.
    if (url === manifest.pageUrl || url.startsWith(`${manifest.pageUrl}#`)) continue;
    problems.push(`evidence: request outside the page: ${url}`);
  }
  for (const failure of manifest.loadFailures) {
    problems.push(`evidence: load failure ${failure}`);
  }
  for (const violation of manifest.cspViolations) {
    problems.push(`evidence: CSP violation ${violation}`);
  }
  for (const error of manifest.consoleErrors) {
    problems.push(`evidence: console error ${error}`);
  }
  for (const error of manifest.diagnostics.compileErrors) {
    problems.push(`evidence: compile error ${error}`);
  }
  for (const issue of manifest.diagnostics.runtimeIssues) {
    problems.push(`evidence: runtime issue ${issue}`);
  }
  if (manifest.axe.violations > 0) {
    problems.push(`evidence: ${manifest.axe.violations} axe violations`);
  }
  if (!manifest.keyboard.passed) problems.push("evidence: keyboard navigation failed");
  if (!manifest.reducedMotion.passed) problems.push("evidence: reduced motion failed");
  if (!manifest.modeSwitch.passed) problems.push("evidence: mode switch lost state");
  const unreached = manifest.modeSwitch.requested.filter(
    (mode) => !manifest.modeSwitch.reached.includes(mode),
  );
  if (unreached.length > 0) {
    problems.push(`evidence: the ${unreached.join(", ")} mode was requested but never reached`);
  }
  if (manifest.modeSwitch.requested.length > 1) {
    const first = manifest.modeSwitch.requested[0];
    const second = manifest.modeSwitch.requested[1];
    if (first === undefined || manifest.modeSwitch.before !== first) {
      problems.push("evidence: the mode switch did not start in the first mode");
    }
    if (second === undefined || manifest.modeSwitch.after !== second) {
      problems.push("evidence: the mode switch did not land in the second mode");
    }
  }
  if (!manifest.voiceLed.passed) problems.push("evidence: voice-led focus failed");
  if (manifest.voiceLed.windows === 0) {
    problems.push("evidence: voice-led focus was never exercised");
  }
  if (!manifest.domMatches.passed) problems.push("evidence: page text differs from the rendered text");
  if (manifest.domMatches.cells === 0) {
    problems.push("evidence: no cell compared the page text with the rendered text");
  }
  if (!manifest.telemetry.passed) problems.push("evidence: telemetry did not update");
  if (!manifest.challenge.passed) problems.push("evidence: challenge did not verify");
  if (manifest.challenge.steps === 0) {
    problems.push("evidence: no challenge step was exercised");
  }
  if (!manifest.touch.passed || manifest.touch.matched === 0) {
    problems.push("evidence: touch targets failed");
  }
  if (!manifest.callouts.passed) {
    const detail = manifest.callouts.problems.slice(0, 3).join("; ");
    problems.push(`evidence: callout budget or separation failed${detail.length > 0 ? ` (${detail})` : ""}`);
  }
  return problems;
}
