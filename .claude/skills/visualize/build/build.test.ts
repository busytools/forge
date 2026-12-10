import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { resolve } from "node:path";
import { before, test } from "node:test";

import { buildPage } from "./build.ts";

const skillRoot = resolve(import.meta.dirname, "..");
const fixture = "fixtures/.gen/clean";

before(() => {
  execFileSync(process.execPath, ["fixtures/run.ts", "--clean"], { cwd: skillRoot, stdio: "pipe" });
});

function withFault<T>(fault: string, run: () => Promise<T>): Promise<T> {
  process.env["VIZ_FAULT"] = fault;
  return run().finally(() => {
    delete process.env["VIZ_FAULT"];
  });
}

test("a draft builds a page with the CSP meta and no voice requirement", async () => {
  const built = await buildPage(skillRoot, fixture, true);
  assert.match(built.html, /Content-Security-Policy/);
  assert.match(built.html, /connect-src 'none'/);
  assert.ok(built.html.includes('id="app"'));
  assert.ok(built.renderedJson.includes('"steps"'));
});

test("a final build verifies the committed clips", async () => {
  const built = await buildPage(skillRoot, fixture, false);
  assert.ok(built.html.length > 10_000);
  assert.match(built.artifactSha256, /^[0-9a-f]{64}$/);
});

test("two builds of the same tree are byte-identical", async () => {
  const first = await buildPage(skillRoot, fixture, false);
  const second = await buildPage(skillRoot, fixture, false);
  assert.equal(first.html, second.html);
});

test("the rendered text covers every step and variant", async () => {
  const built = await buildPage(skillRoot, fixture, true);
  const rendered = JSON.parse(built.renderedJson) as {
    steps: { variant: string; step: number }[];
    variants: string[];
  };
  const cells = new Set(rendered.steps.map((step) => `${step.variant}:${step.step}`));
  assert.equal(cells.size, rendered.steps.length);
  assert.ok(rendered.variants.length >= 1);
});

test("a build timestamp breaks reproducibility", async () => {
  const first = await withFault("timestamp", () => buildPage(skillRoot, fixture, false));
  await new Promise((resolveWait) => setTimeout(resolveWait, 2));
  const second = await withFault("timestamp", () => buildPage(skillRoot, fixture, false));
  assert.notEqual(first.html, second.html);
});

test("a remote asset fails the asset scan", async () => {
  await assert.rejects(
    () => withFault("remote-asset", () => buildPage(skillRoot, fixture, false)),
    /asset scan failed/,
  );
});

test("a missing clip fails the final build", async () => {
  await assert.rejects(
    () => withFault("missing-clip", () => buildPage(skillRoot, fixture, false)),
    /voice check failed/,
  );
});
