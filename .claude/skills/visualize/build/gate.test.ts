import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import {
  existsSync,
  mkdirSync,
  mkdtempSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { before, test } from "node:test";

import { verifyReview, type ReviewInputs } from "../audit/review.ts";
import { EVIDENCE_THEMES, EVIDENCE_WIDTHS } from "../check/manifest.ts";
import type { EvidenceCell, EvidenceManifest, ReviewRecord } from "../kit/model/records.ts";
import type { Rendered } from "../kit/model/types.ts";
import { sha256 } from "./artifact.ts";
import { buildPage } from "./build.ts";
import { CSP_POLICY } from "./csp.ts";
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
  const steps = [...new Set(rendered.steps.map((step) => step.step))];
  const shots = join(rootAbs, "shots");
  rmSync(shots, { recursive: true, force: true });
  mkdirSync(shots, { recursive: true });
  const cells: EvidenceCell[] = [];
  for (const width of EVIDENCE_WIDTHS) {
    for (const theme of EVIDENCE_THEMES) {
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
              settleMs: 700,
              colors: 8,
            });
          }
        }
      }
    }
  }
  const evidence: EvidenceManifest = {
    sceneId: built.name,
    pageUrl: `file:///clean.html`,
    artifactSha256: built.artifactSha256,
    expectedCells: cells.length,
    matrix: {
      widths: [...EVIDENCE_WIDTHS],
      themes: [...EVIDENCE_THEMES],
      variants: [...rendered.variants],
      modes: [...rendered.modes],
      steps,
    },
    cells,
    requests: ["file:///clean.html"],
    loadFailures: [],
    consoleErrors: [],
    cspViolations: [],
    csp: { policy: CSP_POLICY, passed: true },
    diagnostics: { compileErrors: [], runtimeIssues: [] },
    axe: { violations: 0 },
    keyboard: { passed: true },
    reducedMotion: { passed: true, still: true, stepChanged: true, step: 2, exposed: true },
    modeSwitch: {
      passed: true,
      before: rendered.modes[0] ?? null,
      after: rendered.modes[1] ?? rendered.modes[0] ?? null,
      requested: [...rendered.modes],
      reached: [...rendered.modes],
    },
    stateMatches: { passed: true, cells: cells.length },
    voiceLed: { passed: true, steps: 2, windows: 4, links: 2 },
    domMatches: { passed: true, cells: cells.length },
    telemetry: { passed: true },
    challenge: { passed: true, steps: 1, reachable: 1 },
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
    voice: {
      voice: "af_heart",
      model: "fixture-silence",
      revision: "fixture-revision",
      modelFiles: [{ path: "fixture/model_quantized.onnx", sha256: "f".repeat(64) }],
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

test("a {} evidence file is named problems, not a TypeError", async () => {
  writeFileSync(join(rootAbs, "evidence.json"), "{}");
  const result = await runGate(skillRoot, fixture);
  const problems = result.problems.join("\n");
  assert.ok(problems.length > 0);
  assert.match(problems, /evidence: /);
  assert.doesNotMatch(problems, /TypeError/);
  await writeStub();
});

test("a stale voice revision fails the gate", async () => {
  editRecord((record) => {
    record.voice = {
      voice: "af_heart",
      model: "fixture-silence",
      revision: "some-other-revision",
      modelFiles: [{ path: "fixture/model_quantized.onnx", sha256: "f".repeat(64) }],
    };
  });
  const result = await runGate(skillRoot, fixture);
  assert.match(result.problems.join("\n"), /voice revision is stale/);
  await writeStub();
});

test("a record with no voice identity fails the gate", async () => {
  editRecord((record) => {
    delete record.voice;
  });
  const result = await runGate(skillRoot, fixture);
  assert.match(result.problems.join("\n"), /carries no "voice" identity/);
  await writeStub();
});

test("an evidence matrix that names another variant set fails the gate", async () => {
  const path = join(rootAbs, "evidence.json");
  const evidence = JSON.parse(readFileSync(path, "utf8")) as EvidenceManifest;
  evidence.matrix.variants = evidence.matrix.variants.map((variant) => `${variant}-renamed`);
  writeFileSync(path, JSON.stringify(evidence, null, 2));
  const result = await runGate(skillRoot, fixture);
  assert.match(
    result.problems.join("\n"),
    /evidence matrix does not match the build's variants, modes and steps/,
  );
  await writeStub();
});

test("a shot whose bytes moved fails the gate", async () => {
  const record = JSON.parse(readFileSync(join(rootAbs, "review.json"), "utf8")) as ReviewRecord;
  const first = record.shots[0];
  assert.ok(first !== undefined);
  writeFileSync(join(rootAbs, "shots", first.file), "tampered bytes");
  const result = await runGate(skillRoot, fixture);
  assert.match(result.problems.join("\n"), /shot .* hash is stale/);
  await writeStub();
});

test("a voice identity naming another voice fails the gate", async () => {
  editRecord((record) => {
    record.voice = {
      voice: "af_bella",
      model: "fixture-silence",
      revision: "fixture-revision",
      modelFiles: [{ path: "fixture/model_quantized.onnx", sha256: "f".repeat(64) }],
    };
  });
  const result = await runGate(skillRoot, fixture);
  assert.match(result.problems.join("\n"), /voice identity is stale/);
  await writeStub();
});

test("a voice identity with different model file hashes fails the gate", async () => {
  editRecord((record) => {
    record.voice = {
      voice: "af_heart",
      model: "fixture-silence",
      revision: "fixture-revision",
      modelFiles: [{ path: "fixture/model_quantized.onnx", sha256: "e".repeat(64) }],
    };
  });
  const result = await runGate(skillRoot, fixture);
  assert.match(result.problems.join("\n"), /voice model files are stale/);
  await writeStub();
});

/**
 * A self-contained review root for the verifyReview table: every file the
 * verifier's record names is written beside it, and each test mutates one
 * field or one file and expects the matching named problem.
 */
interface ReviewFixture {
  root: string;
  inputs: ReviewInputs;
  record: ReviewRecord;
}

function reviewFixture(): ReviewFixture {
  const root = mkdtempSync(join(tmpdir(), "viz-review-"));
  const artifactSha256 = sha256("artifact");
  const evidenceText = JSON.stringify({
    cells: [
      { file: "a.png", shotSha256: "s1" },
      { file: "b.png", shotSha256: "s2" },
    ],
  });
  writeFileSync(join(root, "evidence.json"), evidenceText);
  const report = `# Review\n\nThe artifact ${artifactSha256} was read.\n`;
  writeFileSync(join(root, "review-report.md"), report);
  const record: ReviewRecord = {
    sceneId: "clean",
    modelSha256: sha256("model"),
    storySha256: sha256("story"),
    renderedSha256: sha256("rendered"),
    artifactSha256,
    evidenceSha256: sha256(evidenceText),
    shots: [
      { file: "a.png", sha256: "s1" },
      { file: "b.png", sha256: "s2" },
    ],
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
      artifactSha256,
    },
  };
  writeFileSync(join(root, "review.json"), JSON.stringify(record, null, 2));
  const evidence = JSON.parse(evidenceText) as unknown as EvidenceManifest;
  const inputs: ReviewInputs = {
    root,
    sceneId: "clean",
    modelSha256: record.modelSha256,
    storySha256: record.storySha256,
    renderedSha256: record.renderedSha256,
    artifactSha256,
    evidence,
  };
  return { root, inputs, record };
}

function withReview(
  edit: (fixture: ReviewFixture) => void,
  expect: RegExp,
): void {
  const fixture = reviewFixture();
  try {
    edit(fixture);
    writeFileSync(join(fixture.root, "review.json"), JSON.stringify(fixture.record, null, 2));
    const problems = verifyReview(fixture.inputs);
    assert.match(problems.join("\n"), expect);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
}

test("a clean review record verifies", () => {
  const fixture = reviewFixture();
  try {
    assert.deepEqual(verifyReview(fixture.inputs), []);
  } finally {
    rmSync(fixture.root, { recursive: true, force: true });
  }
});

const reviewCases: { name: string; edit: (fixture: ReviewFixture) => void; expect: RegExp }[] = [
  {
    name: "model hash",
    edit: (fixture) => {
      fixture.record.modelSha256 = "0".repeat(64);
    },
    expect: /model hash is stale/,
  },
  {
    name: "story hash",
    edit: (fixture) => {
      fixture.record.storySha256 = "0".repeat(64);
    },
    expect: /story hash is stale/,
  },
  {
    name: "rendered hash",
    edit: (fixture) => {
      fixture.record.renderedSha256 = "0".repeat(64);
    },
    expect: /rendered hash is stale/,
  },
  {
    name: "evidence hash",
    edit: (fixture) => {
      fixture.record.evidenceSha256 = "0".repeat(64);
    },
    expect: /evidence hash is stale/,
  },
  {
    name: "report hash",
    edit: (fixture) => {
      writeFileSync(join(fixture.root, "review-report.md"), "# Review\n\nrewritten\n");
    },
    expect: /verifier report hash is stale/,
  },
  {
    name: "recorded shots",
    edit: (fixture) => {
      fixture.record.shots = [{ file: "a.png", sha256: "s1" }];
    },
    expect: /recorded shots do not match the evidence/,
  },
  {
    name: "open finding",
    edit: (fixture) => {
      fixture.record.verdict.findings = [{ id: "f2", text: "open", fixed: false }];
    },
    expect: /finding f2 is open/,
  },
  {
    name: "verifier artifact",
    edit: (fixture) => {
      fixture.record.verifier.artifactSha256 = "0".repeat(64);
    },
    expect: /verifier read a different artifact/,
  },
  {
    name: "missing verifier report",
    edit: (fixture) => {
      rmSync(join(fixture.root, "review-report.md"));
    },
    expect: /verifier report is missing/,
  },
  {
    name: "report that does not name the artifact",
    edit: (fixture) => {
      const text = "# Review\n\nNo hash here.\n";
      writeFileSync(join(fixture.root, "review-report.md"), text);
      fixture.record.verifier.reportSha256 = sha256(text);
    },
    expect: /verifier report does not name the artifact/,
  },
  {
    name: "scene id",
    edit: (fixture) => {
      fixture.record.sceneId = "other-scene";
    },
    expect: /sceneId does not match/,
  },
  {
    name: "empty builder agent",
    edit: (fixture) => {
      fixture.record.builder.agent = "";
    },
    expect: /has no non-empty "builder\.agent" string/,
  },
  {
    name: "empty verifier agent",
    edit: (fixture) => {
      fixture.record.verifier.agent = "";
    },
    expect: /has no non-empty "verifier\.agent" string/,
  },
  {
    // An empty report names the root directory itself; the gate must name
    // that as a problem rather than throw EISDIR out of readFileSync.
    name: "empty verifier report",
    edit: (fixture) => {
      fixture.record.verifier.report = "";
    },
    expect: /has no non-empty "verifier\.report" string/,
  },
];

for (const reviewCase of reviewCases) {
  test(`verifyReview: a stale ${reviewCase.name} fails`, () => {
    withReview(reviewCase.edit, reviewCase.expect);
  });
}
