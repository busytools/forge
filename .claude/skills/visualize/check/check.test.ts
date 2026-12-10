import assert from "node:assert/strict";
import { test } from "node:test";

import type { EvidenceManifest } from "../kit/model/records.ts";
import { verifyManifest } from "./manifest.ts";

const artifact = "a".repeat(64);

function manifest(overrides: Partial<EvidenceManifest> = {}): EvidenceManifest {
  return {
    sceneId: "clean",
    artifactSha256: artifact,
    expectedCells: 2,
    cells: [
      {
        width: 1600,
        theme: "light",
        variant: "quick",
        mode: "2d",
        step: 1,
        stateSha256: "s",
        shotSha256: "t",
        file: "a.png",
      },
      {
        width: 430,
        theme: "dark",
        variant: "slow",
        mode: "3d",
        step: 2,
        stateSha256: "s",
        shotSha256: "t",
        file: "b.png",
      },
    ],
    requests: ["file:///tmp/clean.html"],
    consoleErrors: [],
    cspViolations: [],
    axe: { violations: 0 },
    keyboard: { passed: true },
    reducedMotion: { passed: true },
    modeSwitch: { passed: true },
    voiceLed: { passed: true },
    domMatches: { passed: true },
    telemetry: { passed: true },
    challenge: { passed: true },
    touch: { matched: 10, passed: true },
    callouts: { passed: true, problems: [] },
    ...overrides,
  };
}

test("a clean manifest verifies", () => {
  assert.deepEqual(verifyManifest(manifest(), artifact, 2), []);
});

test("a missing cell fails", () => {
  const value = manifest();
  value.cells.pop();
  assert.match(verifyManifest(value, artifact, 2).join("\n"), /captured 1 of 2 cells/);
});

test("an external request fails", () => {
  const value = manifest({ requests: ["file:///tmp/clean.html", "https://example.com/x"] });
  assert.match(verifyManifest(value, artifact, 2).join("\n"), /non-file request https/);
});

test("an empty request list fails", () => {
  assert.match(
    verifyManifest(manifest({ requests: [] }), artifact, 2).join("\n"),
    /no requests/,
  );
});

test("a console error fails", () => {
  assert.match(
    verifyManifest(manifest({ consoleErrors: ["boom"] }), artifact, 2).join("\n"),
    /console error boom/,
  );
});

test("a CSP violation fails", () => {
  assert.match(
    verifyManifest(
      manifest({ cspViolations: ["style-src https://example.com"] }),
      artifact,
      2,
    ).join("\n"),
    /CSP violation/,
  );
});

test("a stale artifact fails", () => {
  assert.match(verifyManifest(manifest(), "b".repeat(64), 2).join("\n"), /artifact hash/);
});
