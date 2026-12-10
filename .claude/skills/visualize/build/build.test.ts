import assert from "node:assert/strict";
import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { before, test } from "node:test";

import { voiceManifest, writeFixture } from "../fixtures/make.ts";
import { assertSceneId, pageHtml, scanPage, styleBreakout } from "./artifact.ts";
import { buildPage } from "./build.ts";
import { bundlePage } from "./bundle.ts";
import { parseClipManifest } from "./rendered.ts";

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

test("a mode declared with no scene is refused by name", async () => {
  writeFixture("modes-mismatch");
  await assert.rejects(
    () => buildPage(skillRoot, "fixtures/.gen/modes-mismatch", true),
    /mode "3d"/,
  );
});

test("a narration off the model is refused by the content audit", async () => {
  writeFixture("narration-80-vs-55");
  await assert.rejects(
    () => buildPage(skillRoot, "fixtures/.gen/narration-80-vs-55", true),
    /content audit failed[\s\S]*"80 ms"/,
  );
});

test("an impure model is refused by name before anything builds", async () => {
  writeFixture("impure-clock");
  await assert.rejects(
    () => buildPage(skillRoot, "fixtures/.gen/impure-clock", true),
    /purity check failed[\s\S]*Date\.now/,
  );
});

const scanCanaries: { name: string; html: string; label: string }[] = [
  { name: "remote src", html: '<img src="https://example.com/x.png">', label: "remote src" },
  { name: "protocol-relative src", html: '<img src="//example.com/x.png">', label: "remote src" },
  { name: "remote href", html: '<link rel="stylesheet" href="http://example.com/x.css">', label: "remote href" },
  { name: "protocol-relative href", html: '<a href="//example.com/x">x</a>', label: "remote href" },
  { name: "remote srcset", html: '<img srcset="small.png 1x, https://example.com/big.png 2x">', label: "remote srcset" },
  { name: "protocol-relative srcset", html: '<img srcset="//example.com/a.png 2x">', label: "remote srcset" },
  { name: "meta refresh", html: '<meta http-equiv="refresh" content="0;url=https://example.com">', label: "meta refresh" },
  { name: "remote css url", html: "<style>body{background:url(https://example.com/x.png)}</style>", label: "remote css url" },
  { name: "protocol-relative css url", html: "<style>body{background:url(//example.com/x.png)}</style>", label: "remote css url" },
  { name: "remote @import", html: '<style>@import url("https://example.com/x.css");</style>', label: "remote @import" },
  { name: "protocol-relative @import", html: '<style>@import "//example.com/x.css";</style>', label: "remote @import" },
  { name: "location assignment", html: '<script>window.location = "https://example.com"</script>', label: "location assignment" },
  { name: "location href", html: '<script>location.href = "x"</script>', label: "location assignment" },
  { name: "location assign", html: '<script>window.location.assign("https://example.com")</script>', label: "location navigation" },
  { name: "location replace", html: '<script>location.replace("https://example.com")</script>', label: "location navigation" },
  { name: "window.open", html: '<script>window.open("https://example.com")</script>', label: "window.open" },
  { name: "remote clip", html: '<script>const clips = { audio: "https://example.com/x.mp3" };</script>', label: "remote clip" },
  { name: "remote dynamic import", html: '<script>import("https://example.com/x.js")</script>', label: "remote dynamic import" },
  { name: "remote fetch", html: '<script>fetch("https://example.com/x")</script>', label: "remote fetch" },
  { name: "WebSocket", html: "<script>new WebSocket(url)</script>", label: "WebSocket" },
  { name: "XMLHttpRequest", html: "<script>new XMLHttpRequest()</script>", label: "XMLHttpRequest" },
  { name: "new Function", html: "<script>new Function(code)</script>", label: "new Function" },
  { name: "eval", html: "<script>eval(code)</script>", label: "eval" },
];

for (const canary of scanCanaries) {
  test(`the asset scan refuses ${canary.name}`, () => {
    const problems = scanPage(canary.html);
    assert.ok(
      problems.includes(`asset scan: ${canary.label}`),
      `expected "asset scan: ${canary.label}", got ${JSON.stringify(problems)}`,
    );
  });
}

test("the asset scan passes a page that stays inside itself", () => {
  const html = [
    "<style>@font-face{src:url(data:font/woff2;base64,AAAA)}</style>",
    '<script>const hash = window.location.hash; const clips = { audio: "data:audio/wav;base64,AAAA" };</script>',
  ].join("\n");
  assert.deepEqual(scanPage(html), []);
});

test("the lesson stylesheet cannot break out of the style element", () => {
  assert.equal(styleBreakout("body { color: #333; }"), null);
  assert.match(String(styleBreakout("body {}</style><script>")), /<\/style/);
  assert.match(String(styleBreakout("body {}<!--")), /<!--/);
});

test("pageHtml neutralizes a </style defensively", () => {
  const html = pageHtml({ title: "t", css: "body{}</style><script>x</script>", script: "" });
  assert.ok(!html.includes("}</style><script>"));
  assert.ok(html.includes("<\\/style><script>"));
});

test("sceneId is a safe path segment everywhere it names one", () => {
  assert.equal(assertSceneId("forge-architecture"), "forge-architecture");
  for (const bad of ["../evil", "a/b", "a\\b", "..", ".", "Upper", "a b", ""]) {
    assert.throws(() => assertSceneId(bad), /not a safe path segment/, bad);
  }
  assert.throws(
    () => bundlePage(skillRoot, "../evil", join(skillRoot, fixture), false, false),
    /not a safe path segment/,
  );
});

/**
 * A private fixture root for one test: the same generated explanation the
 * fault suite writes, plus a stub voice manifest. Written rather than copied
 * so a parallel test regenerating fixtures/.gen/clean cannot race the copy.
 */
function makeFixtureRoot(name: string, style?: string): string {
  const dir = join(skillRoot, "fixtures", ".gen", name);
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  writeFileSync(
    join(dir, "explanation.ts"),
    ['import { makeExplanation } from "../../make.ts";', 'export default makeExplanation("clean");', ""].join(
      "\n",
    ),
  );
  writeFileSync(
    join(dir, "scene-manifest.ts"),
    ['import { sceneManifest } from "../../make.ts";', 'export default sceneManifest("clean");', ""].join(
      "\n",
    ),
  );
  writeFileSync(join(dir, "voice.json"), JSON.stringify(voiceManifest("clean"), null, 2));
  if (style !== undefined) writeFileSync(join(dir, "style.css"), style);
  return dir;
}

test("a lesson stylesheet with a </style is refused by name", async () => {
  const target = makeFixtureRoot("style-breakout", "body { color: red; }</style><script>alert(1)</script>");
  try {
    await assert.rejects(
      () => buildPage(skillRoot, "fixtures/.gen/style-breakout", true),
      /lesson style\.css contains "<\/style"/,
    );
  } finally {
    rmSync(target, { recursive: true, force: true });
  }
});

test("a remote clip URL is refused by the asset scan", async () => {
  const target = makeFixtureRoot("remote-clip");
  const voicePath = join(target, "voice.json");
  const voice = JSON.parse(readFileSync(voicePath, "utf8")) as {
    variants: Record<string, { audio: string }[]>;
  };
  const first = voice.variants["quick"]?.[0];
  assert.ok(first !== undefined);
  first.audio = "https://example.com/clip.mp3";
  writeFileSync(voicePath, JSON.stringify(voice));
  try {
    await assert.rejects(
      () => buildPage(skillRoot, "fixtures/.gen/remote-clip", false),
      /asset scan failed:[\s\S]*remote clip/,
    );
  } finally {
    rmSync(target, { recursive: true, force: true });
  }
});

test("a truncated voice manifest is a named problem, not a TypeError", () => {
  assert.throws(
    () => parseClipManifest('{"voice":"af_heart","model":"x"', "voice.json"),
    /not valid JSON|clip manifest/,
  );
  assert.throws(
    () => parseClipManifest('{"voice":"af_heart","model":"x","variants":[]}', "voice.json"),
    /clip manifest/,
  );
  const valid = parseClipManifest(
    JSON.stringify({
      voice: "af_heart",
      model: "m",
      variants: {
        quick: [{ step: 1, textSha256: "a", durationMs: 500, type: "audio/wav", audio: "AA==" }],
      },
    }),
    "voice.json",
  );
  assert.equal(valid.variants["quick"]?.length, 1);
});
