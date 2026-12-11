import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import { after, test } from "node:test";
import { pathToFileURL } from "node:url";

import type { Browser } from "puppeteer-core";

import type { EvidenceManifest } from "../kit/model/records.ts";
import type { Explanation } from "../kit/model/types.ts";
import { voiceManifest, voiceManifestFor } from "../fixtures/make.ts";
import { buildPage } from "../build/build.ts";
import { scanPage } from "../build/artifact.ts";
import { CSP_POLICY } from "../build/csp.ts";
import {
  appliedTargetMatches,
  domTextsMatch,
  framesEqual,
  outsideWindowTime,
  reducedMotionPassed,
  runCheck,
  stepDrawingTarget,
  voiceRevertsTo,
  voiceWindowMatches,
  type DomTexts,
} from "./check.ts";
import { MIN_CELL_SETTLE_MS, verifyManifest } from "./manifest.ts";

const skillRoot = resolve(import.meta.dirname, "..");
const artifact = "a".repeat(64);
const pageUrl = "file:///tmp/clean.html";

/**
 * A private fixture root written here rather than read from fixtures/.gen/
 * clean, which parallel test files regenerate.
 */
function makeFixtureRoot(name: string, sceneId?: string): string {
  const dir = join(skillRoot, "fixtures", ".gen", name);
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  const explanation =
    sceneId === undefined
      ? 'export default makeExplanation("clean");'
      : [
          'const explanation = makeExplanation("clean");',
          `explanation.story.sceneId = ${JSON.stringify(sceneId)};`,
          "export default explanation;",
        ].join("\n");
  writeFileSync(
    join(dir, "explanation.ts"),
    ['import { makeExplanation } from "../../make.ts";', explanation, ""].join("\n"),
  );
  writeFileSync(
    join(dir, "scene-manifest.ts"),
    ['import { sceneManifest } from "../../make.ts";', 'export default sceneManifest("clean");', ""].join(
      "\n",
    ),
  );
  writeFileSync(join(dir, "voice.json"), JSON.stringify(voiceManifest("clean"), null, 2));
  return dir;
}

function manifest(overrides: Partial<EvidenceManifest> = {}): EvidenceManifest {
  return {
    sceneId: "clean",
    pageUrl,
    artifactSha256: artifact,
    expectedCells: 2,
    matrix: {
      widths: [1600],
      themes: ["light", "dark"],
      variants: ["quick"],
      modes: ["2d"],
      steps: [1],
    },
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
        settleMs: MIN_CELL_SETTLE_MS + 200,
        drawn: 1,
      },
      {
        width: 1600,
        theme: "dark",
        variant: "quick",
        mode: "2d",
        step: 1,
        stateSha256: "s",
        shotSha256: "t",
        file: "b.png",
        settleMs: MIN_CELL_SETTLE_MS + 200,
        drawn: 1,
      },
    ],
    requests: [pageUrl],
    loadFailures: [],
    consoleErrors: [],
    cspViolations: [],
    csp: { policy: CSP_POLICY, passed: true },
    diagnostics: { compileErrors: [], runtimeIssues: [] },
    axe: { violations: 0 },
    keyboard: { passed: true },
    reducedMotion: {
      passed: true,
      still: true,
      stepChanged: true,
      step: 2,
      exposed: true,
    },
    modeSwitch: { passed: true, before: "2d", after: "3d", requested: ["2d", "3d"], reached: ["2d", "3d"] },
    stateMatches: { passed: true, cells: 2 },
    voiceLed: { passed: true, steps: 2, windows: 4, links: 2 },
    domMatches: { passed: true, cells: 2 },
    telemetry: { passed: true },
    challenge: { passed: true, steps: 1, reachable: 1 },
    touch: { matched: 10, passed: true },
    callouts: { passed: true, problems: [] },
    ...overrides,
  };
}

test("a clean manifest verifies", () => {
  assert.deepEqual(verifyManifest(manifest(), artifact, 2), []);
});

test("an empty evidence object is named problems, not a TypeError", () => {
  const problems = verifyManifest({}, artifact, 2);
  assert.ok(problems.length > 0);
  assert.ok(
    problems.every((problem) => problem.startsWith("evidence: ")),
    problems.join("\n"),
  );
});

test("a corrupted evidence object cannot throw through the verifier", () => {
  const problems = verifyManifest(
    { sceneId: "clean", cells: [{}], matrix: "nope", diagnostics: {} },
    artifact,
    2,
  );
  assert.ok(problems.length > 0);
  assert.ok(problems.every((problem) => problem.startsWith("evidence: ")));
});

test("a missing cell fails", () => {
  const value = manifest();
  value.cells.pop();
  assert.match(verifyManifest(value, artifact, 2).join("\n"), /captured 1 of 2 cells/);
});

test("a duplicated cell and a missing cell fail beyond the count", () => {
  const value = manifest();
  const first = value.cells[0];
  const second = value.cells[1];
  assert.ok(first !== undefined && second !== undefined);
  value.cells = [first, { ...first, file: "b.png" }];
  const problems = verifyManifest(value, artifact, 2).join("\n");
  assert.match(problems, /is duplicated/);
  assert.match(problems, /is missing/);
  assert.doesNotMatch(problems, /captured 1 of 2/);
});

test("a cell outside the matrix fails", () => {
  const value = manifest();
  const first = value.cells[0];
  assert.ok(first !== undefined);
  value.cells = [first, { ...first, step: 2, file: "c.png" }];
  const problems = verifyManifest(value, artifact, 2).join("\n");
  assert.match(problems, /cell .* is outside the matrix/);
  assert.match(problems, /cell .* is missing/);
});

test("a matrix that does not cover expectedCells fails", () => {
  const value = manifest();
  value.matrix.steps = [1, 2];
  assert.match(verifyManifest(value, artifact, 2).join("\n"), /matrix covers 4 combinations/);
});

test("a matrix that repeats an entry fails", () => {
  const value = manifest();
  value.matrix.widths = [1600, 1600];
  assert.match(verifyManifest(value, artifact, 2).join("\n"), /matrix repeats a widths entry/);
});

test("a request outside the page fails", () => {
  const value = manifest({ requests: [pageUrl, "https://example.com/x"] });
  assert.match(verifyManifest(value, artifact, 2).join("\n"), /request outside the page: https/);
});

test("a sibling asset request fails even though it is a file URL", () => {
  const value = manifest({ requests: [pageUrl, "file:///tmp/planted.css"] });
  assert.match(verifyManifest(value, artifact, 2).join("\n"), /request outside the page: file:.*planted/);
});

test("an inline data request passes", () => {
  const value = manifest({ requests: [pageUrl, "data:audio/wav;base64,AAAA"] });
  assert.deepEqual(verifyManifest(value, artifact, 2), []);
});

test("a fragment on the page's own URL passes", () => {
  const value = manifest({ requests: [pageUrl, `${pageUrl}#step=7&theme=dark`] });
  assert.deepEqual(verifyManifest(value, artifact, 2), []);
});

test("an empty request list fails", () => {
  assert.match(
    verifyManifest(manifest({ requests: [] }), artifact, 2).join("\n"),
    /no requests/,
  );
});

test("a manifest with no page URL fails", () => {
  assert.match(verifyManifest(manifest({ pageUrl: "" }), artifact, 2).join("\n"), /no page URL/);
});

test("a load failure fails", () => {
  assert.match(
    verifyManifest(
      manifest({ loadFailures: ["https://example.com/egress net::ERR_NAME_NOT_RESOLVED"] }),
      artifact,
      2,
    ).join("\n"),
    /load failure https:.*ERR_NAME_NOT_RESOLVED/,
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

test("a compile error fails", () => {
  assert.match(
    verifyManifest(
      manifest({ diagnostics: { compileErrors: ["scene.2d: boom"], runtimeIssues: [] } }),
      artifact,
      2,
    ).join("\n"),
    /compile error scene\.2d: boom/,
  );
});

test("a runtime issue fails", () => {
  assert.match(
    verifyManifest(
      manifest({
        diagnostics: { compileErrors: [], runtimeIssues: ["model variant:quick: boom"] },
      }),
      artifact,
      2,
    ).join("\n"),
    /runtime issue model variant:quick: boom/,
  );
});

test("a stale artifact fails", () => {
  assert.match(verifyManifest(manifest(), "b".repeat(64), 2).join("\n"), /artifact hash/);
});

interface DetectorCase {
  name: string;
  edit: (value: EvidenceManifest) => void;
  expect: RegExp;
}

const detectors: DetectorCase[] = [
  {
    name: "expectedCells",
    edit: (value) => {
      value.expectedCells = 3;
    },
    expect: /expected 2 cells, manifest says 3/,
  },
  {
    name: "axe",
    edit: (value) => {
      value.axe.violations = 2;
    },
    expect: /2 axe violations/,
  },
  {
    name: "keyboard",
    edit: (value) => {
      value.keyboard.passed = false;
    },
    expect: /keyboard navigation failed/,
  },
  {
    name: "reducedMotion",
    edit: (value) => {
      value.reducedMotion.passed = false;
    },
    expect: /reduced motion failed/,
  },
  {
    name: "reducedMotion still",
    edit: (value) => {
      value.reducedMotion.still = false;
    },
    expect: /reduced-motion stills at one step differ/,
  },
  {
    name: "reducedMotion step",
    edit: (value) => {
      value.reducedMotion.stepChanged = false;
    },
    expect: /did not move the drawing to its target/,
  },
  {
    name: "reducedMotion step target",
    edit: (value) => {
      value.reducedMotion.step = null;
    },
    expect: /never moved to a later step/,
  },
  {
    name: "reducedMotion applied target",
    edit: (value) => {
      value.reducedMotion.exposed = false;
    },
    expect: /does not expose its applied reveal and camera/,
  },
  {
    name: "csp",
    edit: (value) => {
      value.csp = { policy: "default-src *", passed: false };
    },
    expect: /CSP meta is not the contract policy/,
  },
  {
    name: "stateMatches",
    edit: (value) => {
      value.stateMatches = { passed: false, cells: 2 };
    },
    expect: /did not reach a requested theme, variant, mode or step/,
  },
  {
    name: "stateMatches read",
    edit: (value) => {
      value.stateMatches = { passed: true, cells: 0 };
    },
    expect: /no cell read back the page state/,
  },
  {
    name: "voiceLed windows",
    edit: (value) => {
      value.voiceLed = { passed: true, steps: 2, windows: 1, links: 2 };
    },
    expect: /not every voice link was exercised/,
  },
  {
    name: "cell settle",
    edit: (value) => {
      const first = value.cells[0];
      if (first !== undefined) first.settleMs = 120;
    },
    expect: /under the 500 ms settle floor/,
  },
  {
    name: "drawn cell",
    edit: (value) => {
      const first = value.cells[0];
      if (first !== undefined) first.drawn = 0;
    },
    expect: /the scene drew nothing in 1600\|light\|quick\|2d\|1/,
  },
  {
    name: "drawn cell with no report",
    edit: (value) => {
      const first = value.cells[0] as unknown as Record<string, unknown>;
      delete first["drawn"];
    },
    expect: /the scene reported no drawn count in 1600\|light\|quick\|2d\|1/,
  },
  {
    name: "drawn cell with a non-numeric report",
    edit: (value) => {
      const first = value.cells[0] as unknown as Record<string, unknown>;
      first["drawn"] = "one";
    },
    expect: /the scene reported no drawn count in 1600\|light\|quick\|2d\|1/,
  },
  {
    name: "modeSwitch",
    edit: (value) => {
      value.modeSwitch.passed = false;
    },
    expect: /mode switch lost state/,
  },
  {
    name: "modeSwitch before",
    edit: (value) => {
      value.modeSwitch.before = "3d";
    },
    expect: /did not start in the first mode/,
  },
  {
    name: "modeSwitch after",
    edit: (value) => {
      value.modeSwitch.after = null;
    },
    expect: /did not land in the second mode/,
  },
  {
    name: "modeSwitch reached",
    edit: (value) => {
      value.modeSwitch.reached = ["2d"];
    },
    expect: /3d mode was requested but never reached/,
  },
  {
    name: "voiceLed",
    edit: (value) => {
      value.voiceLed.passed = false;
    },
    expect: /voice-led focus failed/,
  },
  {
    name: "voiceLed exercised",
    edit: (value) => {
      value.voiceLed = { passed: true, steps: 2, windows: 0, links: 0 };
    },
    expect: /no voice link was exercised/,
  },
  {
    name: "domMatches",
    edit: (value) => {
      value.domMatches.passed = false;
    },
    expect: /page text differs/,
  },
  {
    name: "domMatches cells",
    edit: (value) => {
      value.domMatches.cells = 0;
    },
    expect: /no cell compared the page text/,
  },
  {
    name: "telemetry",
    edit: (value) => {
      value.telemetry.passed = false;
    },
    expect: /telemetry did not update/,
  },
  {
    name: "challenge",
    edit: (value) => {
      value.challenge.passed = false;
    },
    expect: /challenge did not verify/,
  },
  {
    name: "challenge steps",
    edit: (value) => {
      value.challenge.steps = 0;
    },
    expect: /no challenge step was exercised/,
  },
  {
    name: "touch",
    edit: (value) => {
      value.touch = { matched: 10, passed: false };
    },
    expect: /touch targets failed/,
  },
  {
    name: "callouts",
    edit: (value) => {
      value.callouts = { passed: false, problems: ["step 2: a overlaps b"] };
    },
    expect: /callout budget or separation failed \(step 2: a overlaps b\)/,
  },
];

for (const detector of detectors) {
  test(`the ${detector.name} detector fails the manifest`, () => {
    const value = manifest();
    detector.edit(value);
    const problems = verifyManifest(value, artifact, 2);
    assert.match(problems.join("\n"), detector.expect);
  });
}

test("a missing later step is named without the exposure problem", () => {
  // With no later drawing target the check never compared a step change, so
  // the missing step is the failure to name; the exposure message belongs to
  // the later-step probe and must stay quiet here, even though the page
  // reports no applied target either.
  const value = manifest({
    reducedMotion: {
      passed: false,
      still: true,
      stepChanged: true,
      step: null,
      exposed: false,
    },
  });
  const problems = verifyManifest(value, artifact, 2).join("\n");
  assert.match(
    problems,
    /reduced motion never moved to a later step; no later step has a different drawing target/,
  );
  assert.doesNotMatch(problems, /does not expose its applied reveal and camera/);
});

test("a missing drawn report is named distinctly from a reported zero", () => {
  const zero = manifest();
  const zeroCell = zero.cells[0];
  assert.ok(zeroCell !== undefined);
  zeroCell.drawn = 0;
  const zeroProblems = verifyManifest(zero, artifact, 2).join("\n");
  assert.match(zeroProblems, /the scene drew nothing in 1600\|light\|quick\|2d\|1/);
  assert.doesNotMatch(zeroProblems, /reported no drawn count/);
  const missing = manifest();
  const missingCell = missing.cells[0] as unknown as Record<string, unknown>;
  delete missingCell["drawn"];
  const missingProblems = verifyManifest(missing, artifact, 2).join("\n");
  assert.match(missingProblems, /the scene reported no drawn count in 1600\|light\|quick\|2d\|1/);
  assert.doesNotMatch(missingProblems, /the scene drew nothing in /);
});

test("domTextsMatch: every rendered text node is compared, not the state", () => {
  const texts = {
    title: "The composer",
    narration: "One frame leaves",
    callouts: [{ label: "the composer" }],
    challenge: null,
  };
  const dom: DomTexts = {
    title: "The composer",
    narration: "One frame leaves",
    callouts: ["the composer"],
    challenge: null,
  };
  assert.equal(domTextsMatch(texts, dom), true);
  assert.equal(domTextsMatch(texts, { ...dom, title: "Other" }), false);
  assert.equal(domTextsMatch(texts, { ...dom, narration: "Changed" }), false);
  assert.equal(domTextsMatch(texts, { ...dom, callouts: ["other"] }), false);
  assert.equal(domTextsMatch(texts, { ...dom, callouts: [] }), false);
  const challenged = { ...texts, challenge: "Reach 8" };
  assert.equal(domTextsMatch(challenged, { ...dom, challenge: "Reach 8" }), true);
  assert.equal(domTextsMatch(challenged, { ...dom, challenge: "Reach 9" }), false);
});

test("voiceWindowMatches rejects the vacuous states the old assertion accepted", () => {
  assert.equal(voiceWindowMatches("composer", ["composer"], "composer"), true);
  // The part is in focus but the playhead is not naming the link.
  assert.equal(voiceWindowMatches(null, ["composer"], "composer"), false);
  assert.equal(voiceWindowMatches("other", ["composer"], "composer"), false);
  // The focus carries more than the link's part.
  assert.equal(voiceWindowMatches("composer", ["result", "composer"], "composer"), false);
  assert.equal(voiceWindowMatches("composer", null, "composer"), false);
  assert.equal(voiceRevertsTo(null, ["result"], ["result"]), true);
  assert.equal(voiceRevertsTo("composer", ["result"], ["result"]), false);
  assert.equal(voiceRevertsTo(null, null, ["result"]), false);
  assert.equal(voiceRevertsTo(null, null, null), true);
});

test("outsideWindowTime: after the last link, before the first, or neither", () => {
  assert.equal(outsideWindowTime([{ startFraction: 0.2, endFraction: 0.4 }], 10), 7);
  assert.equal(outsideWindowTime([{ startFraction: 0.6, endFraction: 1 }], 10), 3);
  assert.equal(outsideWindowTime([{ startFraction: 0, endFraction: 1 }], 10), null);
  assert.equal(
    outsideWindowTime(
      [
        { startFraction: 0.1, endFraction: 0.2 },
        { startFraction: 0.5, endFraction: 0.7 },
      ],
      10,
    ),
    8.5,
  );
  assert.equal(outsideWindowTime([], 10), null);
  assert.equal(outsideWindowTime([{ startFraction: 0.2, endFraction: 0.4 }], 0), null);
});

interface OneFileFiles {
  dir: string;
  cleanUrl: string;
  plantedUrl: string;
}

let filesPromise: Promise<OneFileFiles> | null = null;
let browserPromise: Promise<Browser> | null = null;

/**
 * The browser stack is imported lazily on purpose: the model purity check
 * traps `process.env` while it evaluates, and puppeteer's imports read it, so
 * the build has to finish before the browser enters the process.
 */
async function browserModule(): Promise<typeof import("./browser.ts")> {
  return import("./browser.ts");
}

function oneFileFiles(): Promise<OneFileFiles> {
  if (filesPromise === null) {
    filesPromise = (async (): Promise<OneFileFiles> => {
      makeFixtureRoot("one-file");
      const built = await buildPage(skillRoot, "fixtures/.gen/one-file", false);
      const dir = mkdtempSync(join(tmpdir(), "viz-onefile-"));
      const cleanUrl = pathToFileURL(join(dir, "clean.html")).href;
      const plantedUrl = pathToFileURL(join(dir, "planted.html")).href;
      writeFileSync(join(dir, "clean.html"), built.html);
      writeFileSync(
        join(dir, "planted.html"),
        built.html.replace("</head>", '<link rel="stylesheet" href="./planted.css">\n</head>'),
      );
      writeFileSync(join(dir, "planted.css"), "body{}\n");
      return { dir, cleanUrl, plantedUrl };
    })();
  }
  return filesPromise;
}

async function browserOrSkip(t: { skip: (message: string) => void }): Promise<Browser | null> {
  const module = await browserModule();
  try {
    module.resolveChrome();
  } catch (error) {
    t.skip(error instanceof Error ? error.message : String(error));
    return null;
  }
  if (browserPromise === null) browserPromise = module.launch();
  return browserPromise;
}

after(async () => {
  if (browserPromise !== null) await (await browserPromise).close();
  if (filesPromise !== null) rmSync((await filesPromise).dir, { recursive: true, force: true });
  rmSync(join(skillRoot, "fixtures", ".gen", "one-file"), { recursive: true, force: true });
});

test("one file: the built page carries its clips and fonts inline", async () => {
  const root = makeFixtureRoot("one-file");
  const built = await buildPage(skillRoot, "fixtures/.gen/one-file", false);
  const voice = JSON.parse(readFileSync(join(root, "voice.json"), "utf8")) as {
    variants: Record<string, { audio: string }[]>;
  };
  const audio = voice.variants["quick"]?.[0]?.audio;
  assert.ok(audio !== undefined && audio.length > 0);
  assert.ok(built.html.includes(audio), "the clip bytes are inlined");
  assert.ok(built.html.includes("data:font/woff2;base64,"), "the fonts are inlined");
  assert.ok(!/url\(\s*["']?(?:fonts\/|\.\.?\/)/.test(built.html), "no font is a relative file");
  assert.deepEqual(scanPage(built.html), []);
});

test("one file: the page opens alone with no request beyond itself", async (t) => {
  const files = await oneFileFiles();
  const browser = await browserOrSkip(t);
  if (browser === null) return;
  const page = await browser.newPage();
  try {
    const requests: string[] = [];
    page.on("request", (request) => requests.push(request.url()));
    await page.goto(files.cleanUrl, { waitUntil: "load" });
    const extra = requests.filter((url) => url !== files.cleanUrl && !/^(data|blob):/.test(url));
    assert.deepEqual(extra, []);
    const problems = verifyManifest(manifest({ pageUrl: files.cleanUrl, requests }), artifact, 2);
    assert.ok(!problems.some((problem) => problem.includes("request outside")));
  } finally {
    await page.close();
  }
});

test("one file: a planted sibling asset is a request the manifest fails", async (t) => {
  const files = await oneFileFiles();
  const browser = await browserOrSkip(t);
  if (browser === null) return;
  const page = await browser.newPage();
  try {
    const requests: string[] = [];
    page.on("request", (request) => requests.push(request.url()));
    await page.goto(files.plantedUrl, { waitUntil: "load" });
    const sibling = requests.find((url) => url.endsWith("/planted.css"));
    assert.ok(sibling !== undefined, `no sibling request (saw ${requests.join(", ")})`);
    const problems = verifyManifest(manifest({ pageUrl: files.plantedUrl, requests }), artifact, 2);
    assert.ok(problems.some((problem) => problem.includes(`request outside the page: ${sibling}`)));
  } finally {
    await page.close();
  }
});

test("egress: the launcher refuses every non-local host", async (t) => {
  const browser = await browserOrSkip(t);
  if (browser === null) return;
  const page = await browser.newPage();
  try {
    await assert.rejects(
      () => page.goto("https://example.com/egress", { timeout: 10000 }),
      /ERR_NAME_NOT_RESOLVED|net::ERR_/,
    );
  } finally {
    await page.close();
  }
});

test("framesEqual tolerates capture noise but not motion", async () => {
  const { default: sharp } = await import("sharp");
  const width = 40;
  const height = 40;
  const encode = async (pixels: Buffer): Promise<Buffer> =>
    sharp(pixels, { raw: { width, height, channels: 3 } }).png().toBuffer();
  const pixels = Buffer.alloc(width * height * 3, 30);
  const same = await encode(pixels);
  const noisyPixels = Buffer.from(pixels);
  noisyPixels[0] = 31;
  const noisy = await encode(noisyPixels);
  const movedPixels = Buffer.alloc(width * height * 3, 30);
  movedPixels[0] = 30;
  movedPixels[3] = 200;
  const moved = await encode(movedPixels);
  assert.equal(await framesEqual(same, noisy), true);
  assert.equal(await framesEqual(same, moved), false);
});

test("stepDrawingTarget compares drawing targets, not the step label", () => {
  const step = (reveal: string[] | null, camera: string) => ({
    step: 1,
    title: "t",
    tab: null,
    callouts: [],
    focus: null,
    reveal,
    camera,
    hasTryOut: false,
  });
  assert.equal(stepDrawingTarget(step(null, "front")), stepDrawingTarget(step(null, "front")));
  assert.notEqual(stepDrawingTarget(step(null, "front")), stepDrawingTarget(step(null, "top")));
  assert.notEqual(stepDrawingTarget(step(null, "front")), stepDrawingTarget(step(["a"], "front")));
  assert.equal(stepDrawingTarget(undefined), null);
});

test("appliedTargetMatches asserts exposed reveal and camera against the target", () => {
  const target = { reveal: ["coil"], camera: "coil" };
  assert.deepEqual(appliedTargetMatches({ reveal: ["coil"], camera: "coil" }, target), {
    exposed: true,
    passed: true,
  });
  assert.deepEqual(appliedTargetMatches({ reveal: ["coil"], camera: "hero" }, target), {
    exposed: true,
    passed: false,
  });
  assert.deepEqual(appliedTargetMatches({ reveal: null, camera: "coil" }, target), {
    exposed: true,
    passed: false,
  });
  // A camera exposed as an object is compared by its preset; one the probe
  // cannot read against the preset is not exposure.
  assert.deepEqual(appliedTargetMatches({ camera: { preset: "coil" } }, target), {
    exposed: true,
    passed: true,
  });
  assert.deepEqual(appliedTargetMatches({ camera: { preset: "hero" } }, target), {
    exposed: true,
    passed: false,
  });
  assert.deepEqual(appliedTargetMatches({ camera: { zoom: 2 } }, target), {
    exposed: false,
    passed: true,
  });
  // The capability is optional: no probe means nothing to compare, not a failure.
  assert.deepEqual(appliedTargetMatches({}, target), { exposed: false, passed: true });
});

test("a reduced-motion pass is only recorded when the probe ran", () => {
  assert.equal(reducedMotionPassed(true, true, true, true, true), true);
  // No later drawing target, so nothing was compared.
  assert.equal(reducedMotionPassed(false, true, true, true, true), false);
  assert.equal(reducedMotionPassed(true, false, true, true, true), false);
  assert.equal(reducedMotionPassed(true, true, false, true, true), false);
  // The page exposed nothing, so there was no applied target to compare.
  assert.equal(reducedMotionPassed(true, true, true, false, true), false);
  // The probe exposed a target but the page had not landed it.
  assert.equal(reducedMotionPassed(true, true, true, true, false), false);
});

/**
 * A root whose two steps name different camera targets and whose scene has
 * no settle(): it records the camera it was handed and reports it as its
 * applied target, but never repaints, so under reduced motion the step
 * change can never land in the drawing. The probe is present, so the failure
 * is the still drawing rather than an absent applied target.
 */
function makeNoSettleRoot(): string {
  const dir = join(skillRoot, "fixtures", ".gen", "no-settle");
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  writeFileSync(
    join(dir, "explanation.ts"),
    [
      'import { makeExplanation } from "../../make.ts";',
      "",
      'const explanation = makeExplanation("clean");',
      'explanation.story.sceneId = "no-settle";',
      'explanation.story.steps[1].camera = { preset: "top" };',
      "const noSettle = (primitive: string) => ({",
      "  PRIMITIVES: [primitive],",
      "  mount() {",
      '    let reveal = null;',
      '    let camera = "front";',
      "    return {",
      "      setFocus() {},",
      "      setReveal(ids) { reveal = ids; },",
      "      setCamera(preset) { camera = preset; },",
      "      resetCamera() {},",
      "      setTheme() {}, resize() {},",
      "      getCalloutPos() { return null; },",
      "      update() {}, dispose() {},",
      "      appliedTarget() { return { reveal, camera }; },",
      "      drawn() { return 1; },",
      "    };",
      "  },",
      "});",
      'explanation.scenes = { "2d": noSettle("strip"), "3d": noSettle("nodeBlock") };',
      "export default explanation;",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(dir, "scene-manifest.ts"),
    ['import { sceneManifest } from "../../make.ts";', 'export default sceneManifest("clean");', ""].join(
      "\n",
    ),
  );
  writeFileSync(join(dir, "voice.json"), JSON.stringify(voiceManifest("clean"), null, 2));
  return dir;
}

/**
 * A root whose two steps share one drawing target while its scene still
 * reports what it applied. Both steps name the front camera, so the check
 * finds no later target to compare, but the applied-target probe must run
 * at step 0 rather than being skipped with the step change.
 */
function makeSingleTargetRoot(): string {
  const dir = join(skillRoot, "fixtures", ".gen", "single-target");
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  writeFileSync(
    join(dir, "explanation.ts"),
    [
      'import { makeExplanation } from "../../make.ts";',
      "",
      'const explanation = makeExplanation("clean");',
      'explanation.story.sceneId = "single-target";',
      'explanation.story.steps[1].camera = { preset: "front" };',
      "export default explanation;",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(dir, "scene-manifest.ts"),
    ['import { sceneManifest } from "../../make.ts";', 'export default sceneManifest("clean");', ""].join(
      "\n",
    ),
  );
  writeFileSync(join(dir, "voice.json"), JSON.stringify(voiceManifest("clean"), null, 2));
  return dir;
}

/**
 * The check's VIZ_FAULT hooks each plant one defect the check must report.
 * They spawn the real check so the hook lives where production runs it.
 */
interface FaultCase {
  fault: string;
  expect: RegExp;
}

const faultCases: FaultCase[] = [
  { fault: "external-request", expect: /request outside the page: https:\/\/example\.com\/planted\.css|CSP violation|load failure https:/ },
  { fault: "navigation", expect: /load failure https:\/\/example\.com\/egress|navigated away/ },
  { fault: "missing-cell", expect: /is missing|captured 1 of 2 cells/ },
  { fault: "blank-stage", expect: /the scene drew nothing in \d+\|\w+\|\w+\|\w+\|\d+/ },
  { fault: "stale-state", expect: /did not reach a requested theme, variant, mode or step/ },
];

/**
 * A root whose first step carries two voice markers. Two links on one step
 * is the case a links[0] regression would silently pass: with one link per
 * step, the exercised-window count equals the link count either way.
 */
async function makeTwoMarkerRoot(): Promise<string> {
  const dir = join(skillRoot, "fixtures", ".gen", "two-markers");
  rmSync(dir, { recursive: true, force: true });
  mkdirSync(dir, { recursive: true });
  writeFileSync(
    join(dir, "explanation.ts"),
    [
      'import { makeExplanation } from "../../make.ts";',
      "",
      'const explanation = makeExplanation("clean");',
      'explanation.story.sceneId = "two-markers";',
      // The markers open at the first character and close on the last, so no
      // point of the narration is outside every window: the exercised-window
      // count is the link count when every link is walked, and 1 when only
      // links[0] is.
      'explanation.story.steps[0].narration = "[The composer sends one frame|composer] ' +
        '[Each call adds one frame|frames] over {calls}, so the turn carries {frames}. ' +
        '[A {pad} gap separates the frames.|frames]";',
      "export default explanation;",
      "",
    ].join("\n"),
  );
  writeFileSync(
    join(dir, "scene-manifest.ts"),
    ['import { sceneManifest } from "../../make.ts";', 'export default sceneManifest("clean");', ""].join(
      "\n",
    ),
  );
  const module = (await import(pathToFileURL(join(dir, "explanation.ts")).href)) as {
    default: Explanation;
  };
  writeFileSync(join(dir, "voice.json"), JSON.stringify(voiceManifestFor(module.default), null, 2));
  return dir;
}

for (const faultCase of faultCases) {
  test(`the check's ${faultCase.fault} fault hook fails the run`, async (t) => {
    const browser = await browserOrSkip(t);
    if (browser === null) return;
    const root = makeFixtureRoot("hook-fault", "hook-fault");
    try {
      const result = spawnSync(
        process.execPath,
        ["check/check.ts", "fixtures/.gen/hook-fault"],
        {
          cwd: skillRoot,
          encoding: "utf8",
          env: { ...process.env, VIZ_FAULT: faultCase.fault },
          timeout: 180000,
        },
      );
      const output = `${result.stdout}\n${result.stderr}`;
      assert.equal(result.status, 1, output);
      assert.match(output, faultCase.expect);
      assert.match(output, /check: FAIL/);
    } finally {
      rmSync(root, { recursive: true, force: true });
      rmSync(join(skillRoot, "dist", "hook-fault.html"), { force: true });
      rmSync(join(skillRoot, "dist", "hook-fault.rendered.json"), { force: true });
    }
  });
}

test("the check exercises every voice link on a step with two markers", async (t) => {
  const browser = await browserOrSkip(t);
  if (browser === null) return;
  const root = await makeTwoMarkerRoot();
  try {
    const result = spawnSync(
      process.execPath,
      ["check/check.ts", "fixtures/.gen/two-markers"],
      { cwd: skillRoot, encoding: "utf8", timeout: 240000 },
    );
    const evidencePath = join(root, "evidence.json");
    assert.ok(
      existsSync(evidencePath),
      `the check wrote no evidence: ${result.stdout}\n${result.stderr}`,
    );
    const evidence = JSON.parse(readFileSync(evidencePath, "utf8")) as EvidenceManifest;
    assert.ok(evidence.voiceLed.links >= 2, JSON.stringify(evidence.voiceLed));
    assert.ok(evidence.voiceLed.windows >= 2, JSON.stringify(evidence.voiceLed));
  } finally {
    rmSync(root, { recursive: true, force: true });
    rmSync(join(skillRoot, "dist", "two-markers.html"), { force: true });
    rmSync(join(skillRoot, "dist", "two-markers.rendered.json"), { force: true });
  }
});

test("the check fails a step change its scene never settles", async (t) => {
  const browser = await browserOrSkip(t);
  if (browser === null) return;
  const root = makeNoSettleRoot();
  try {
    const result = spawnSync(
      process.execPath,
      ["check/check.ts", "fixtures/.gen/no-settle"],
      { cwd: skillRoot, encoding: "utf8", timeout: 240000 },
    );
    const output = `${result.stdout}\n${result.stderr}`;
    assert.equal(result.status, 1, output);
    assert.match(output, /did not move the drawing to its target/, output);
    // The scene reports its applied target and a drawn count, so the failure
    // to name is the still drawing, not an absent probe or a blank cell.
    assert.doesNotMatch(output, /does not expose its applied reveal and camera/, output);
    assert.doesNotMatch(output, /drew nothing|reported no drawn count/, output);
  } finally {
    rmSync(root, { recursive: true, force: true });
    rmSync(join(skillRoot, "dist", "no-settle.html"), { force: true });
    rmSync(join(skillRoot, "dist", "no-settle.rendered.json"), { force: true });
  }
});

test("a single drawing target still probes the applied target", async (t) => {
  const module = await browserModule();
  try {
    module.resolveChrome();
  } catch (error) {
    t.skip(error instanceof Error ? error.message : String(error));
    return;
  }
  const root = makeSingleTargetRoot();
  try {
    const result = await runCheck(skillRoot, "fixtures/.gen/single-target");
    const reduced = result.manifest.reducedMotion;
    assert.equal(reduced.exposed, true, result.problems.join("\n"));
    assert.equal(reduced.step, null, result.problems.join("\n"));
    const problems = result.problems.join("\n");
    assert.match(problems, /reduced motion never moved to a later step/, problems);
    // The scene reports its applied target, so the failure to name is the
    // missing later step, not an absent probe.
    assert.doesNotMatch(problems, /does not expose its applied reveal and camera/, problems);
    assert.doesNotMatch(problems, /did not move the drawing to its target/, problems);
  } finally {
    rmSync(root, { recursive: true, force: true });
    rmSync(join(skillRoot, "dist", "single-target.html"), { force: true });
    rmSync(join(skillRoot, "dist", "single-target.rendered.json"), { force: true });
  }
});

test("the check passes a clean page with two drawing targets", async (t) => {
  const browser = await browserOrSkip(t);
  if (browser === null) return;
  const root = makeFixtureRoot("clean-pass", "clean-pass");
  try {
    const result = spawnSync(
      process.execPath,
      ["check/check.ts", "fixtures/.gen/clean-pass"],
      {
        cwd: skillRoot,
        encoding: "utf8",
        env: { ...process.env, VIZ_FAULT: "" },
        timeout: 240000,
      },
    );
    const output = `${result.stdout}\n${result.stderr}`;
    assert.equal(result.status, 0, output);
    assert.match(output, /check: PASS/, output);
    const evidence = JSON.parse(readFileSync(join(root, "evidence.json"), "utf8")) as EvidenceManifest;
    const reduced = evidence.reducedMotion;
    assert.equal(reduced.passed, true, JSON.stringify(reduced));
    assert.equal(reduced.stepChanged, true, JSON.stringify(reduced));
    assert.equal(reduced.exposed, true, JSON.stringify(reduced));
    assert.equal(reduced.step, 2, JSON.stringify(reduced));
  } finally {
    rmSync(root, { recursive: true, force: true });
    rmSync(join(skillRoot, "dist", "clean-pass.html"), { force: true });
    rmSync(join(skillRoot, "dist", "clean-pass.rendered.json"), { force: true });
  }
});

test("the check's console-error fault hook fails the run", async (t) => {
  const browser = await browserOrSkip(t);
  if (browser === null) return;
  const root = makeFixtureRoot("hook-fault", "hook-fault");
  try {
    const result = spawnSync(
      process.execPath,
      ["check/check.ts", "fixtures/.gen/hook-fault"],
      {
        cwd: skillRoot,
        encoding: "utf8",
        env: { ...process.env, VIZ_FAULT: "console-error" },
        timeout: 180000,
      },
    );
    const output = `${result.stdout}\n${result.stderr}`;
    assert.equal(result.status, 1, output);
    assert.match(output, /console error planted console error/);
    assert.match(output, /check: FAIL/);
  } finally {
    rmSync(root, { recursive: true, force: true });
    rmSync(join(skillRoot, "dist", "hook-fault.html"), { force: true });
    rmSync(join(skillRoot, "dist", "hook-fault.rendered.json"), { force: true });
  }
});
