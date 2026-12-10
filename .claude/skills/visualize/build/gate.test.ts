import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { existsSync, mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { before, test } from "node:test";

import type { EvidenceCell, EvidenceManifest, ReviewRecord } from "../kit/model/records.ts";
import type { Rendered } from "../kit/model/types.ts";
import { sha256 } from "./artifact.ts";
import { buildPage } from "./build.ts";
import { runGate } from "./gate.ts";

const skillRoot = resolve(import.meta.dirname, "..");
const fixture = "fixtures/.gen/clean";
const rootAbs = join(skillRoot, fixture);

async function writeStub(): Promise<void> {
  const built = await buildPage(skillRoot, fixture, false);
  const dist = join(skillRoot, "dist");
  mkdirSync(dist, { recursive: true });
  writeFileSync(join(dist, `${built.name}.html`), built.html);
  writeFileSync(join(dist, `${built.name}.rendered.json`), built.renderedJson);
  const rendered = JSON.parse(built.renderedJson) as Rendered;
  const stepCount = rendered.steps.length / rendered.variants.length;
  const shots = join(rootAbs, "shots");
  rmSync(shots, { recursive: true, force: true });
  mkdirSync(shots, { recursive: true });
  const cells: EvidenceCell[] = [];
  for (const width of [1600, 430]) {
    for (const theme of ["light", "dark"]) {
      for (const variant of rendered.variants) {
        for (const mode of rendered.modes) {
          for (let index = 1; index <= stepCount; index += 1) {
            const file = `${width}-${theme}-${variant}-${mode}-step${index}.png`;
            const bytes = Buffer.from(`shot-${file}`);
            writeFileSync(join(shots, file), bytes);
            cells.push({
              width,
              theme,
              variant,
              mode,
              step: index,
              stateSha256: sha256(`state-${file}`),
              shotSha256: sha256(bytes),
              file,
            });
          }
        }
      }
    }
  }
  const evidence: EvidenceManifest = {
    sceneId: built.name,
    artifactSha256: built.artifactSha256,
    expectedCells: cells.length,
    cells,
    requests: ["file:///clean.html"],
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
  };
  writeFileSync(join(rootAbs, "evidence.json"), JSON.stringify(evidence, null, 2));
  const report = `# Review\n\nThe artifact ${built.artifactSha256} was read.\n`;
  writeFileSync(join(rootAbs, "review-report.md"), report);
  const modelPath = existsSync(join(rootAbs, "model.ts"))
    ? join(rootAbs, "model.ts")
    : join(rootAbs, "explanation.ts");
  const record: ReviewRecord = {
    sceneId: built.name,
    modelSha256: sha256(readFileSync(modelPath)),
    storySha256: sha256(readFileSync(join(rootAbs, "explanation.ts"))),
    renderedSha256: sha256(built.renderedJson),
    artifactSha256: built.artifactSha256,
    evidenceSha256: sha256(readFileSync(join(rootAbs, "evidence.json"))),
    shots: cells.map((cell) => ({ file: cell.file, sha256: cell.shotSha256 })),
    verdict: {
      status: "pass",
      summary: "stub",
      findings: [{ id: "f1", text: "stub", fixed: true }],
    },
    builder: { agent: "builder" },
    verifier: {
      agent: "verifier",
      report: "review-report.md",
      reportSha256: sha256(report),
      artifactSha256: built.artifactSha256,
    },
  };
  writeFileSync(join(rootAbs, "review.json"), JSON.stringify(record, null, 2));
}

function editRecord(edit: (record: ReviewRecord) => void): void {
  const path = join(rootAbs, "review.json");
  const record = JSON.parse(readFileSync(path, "utf8")) as ReviewRecord;
  edit(record);
  writeFileSync(path, JSON.stringify(record, null, 2));
}

before(async () => {
  execFileSync(process.execPath, ["fixtures/run.ts", "--clean"], { cwd: skillRoot, stdio: "pipe" });
  await writeStub();
});

test("a clean record passes the gate", async () => {
  const result = await runGate(skillRoot, fixture);
  assert.deepEqual(result.problems, []);
});

test("a stale artifact fails", async () => {
  editRecord((record) => {
    record.artifactSha256 = "0".repeat(64);
  });
  const result = await runGate(skillRoot, fixture);
  assert.match(result.problems.join("\n"), /artifact hash is stale/);
  await writeStub();
});

test("a self-review fails", async () => {
  editRecord((record) => {
    record.verifier.agent = record.builder.agent;
  });
  const result = await runGate(skillRoot, fixture);
  assert.match(result.problems.join("\n"), /verifier is the builder/);
  await writeStub();
});

test("a fail verdict fails", async () => {
  editRecord((record) => {
    record.verdict.status = "fail";
  });
  const result = await runGate(skillRoot, fixture);
  assert.match(result.problems.join("\n"), /verdict is fail/);
  await writeStub();
});

test("a missing shot fails", async () => {
  const record = JSON.parse(readFileSync(join(rootAbs, "review.json"), "utf8")) as ReviewRecord;
  const first = record.shots[0];
  if (first !== undefined) rmSync(join(rootAbs, "shots", first.file));
  const result = await runGate(skillRoot, fixture);
  assert.match(result.problems.join("\n"), /shot .* is missing/);
  await writeStub();
});
