import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

import type { Page } from "puppeteer-core";

import { sha256 } from "../build/artifact.ts";
import { buildPage } from "../build/build.ts";
import type { Diagnostics, StudioApi, StudioStateView } from "../kit/director/api.ts";
import type { EvidenceCell, EvidenceManifest } from "../kit/model/records.ts";
import type { Rendered } from "../kit/model/types.ts";
import { launch } from "./browser.ts";
import { verifyManifest } from "./manifest.ts";

const WIDTHS = [1600, 430] as const;

function wait(ms: number): Promise<void> {
  return new Promise((resolveWait) => setTimeout(resolveWait, ms));
}

interface StudioWindow {
  __studio: StudioApi;
}

export interface CheckResult {
  manifest: EvidenceManifest;
  problems: string[];
  shotsDir: string;
}

function getState(page: Page): Promise<StudioStateView> {
  return page.evaluate(() => (window as unknown as StudioWindow).__studio.state());
}

function getDiagnostics(page: Page): Promise<Diagnostics> {
  return page.evaluate(() => (window as unknown as StudioWindow).__studio.diagnostics());
}

async function call(page: Page, name: string, value: unknown): Promise<void> {
  await page.evaluate(
    (action, payload) => {
      const api = (window as unknown as StudioWindow).__studio as unknown as Record<
        string,
        (argument: unknown) => void
      >;
      const fn = api[action];
      if (fn !== undefined) fn(payload);
    },
    name,
    value,
  );
}

function inflate(box: { x: number; y: number; w: number; h: number }, by: number): {
  x: number;
  y: number;
  w: number;
  h: number;
} {
  return { x: box.x - by, y: box.y - by, w: box.w + by * 2, h: box.h + by * 2 };
}

function intersects(
  a: { x: number; y: number; w: number; h: number },
  b: { x: number; y: number; w: number; h: number },
): boolean {
  return !(a.x + a.w <= b.x || b.x + b.w <= a.x || a.y + a.h <= b.y || b.y + b.h <= a.y);
}

async function chromeRects(
  page: Page,
): Promise<{ name: string; x: number; y: number; w: number; h: number }[]> {
  return page.evaluate(() => {
    const selectors = [".sd-top", ".sd-dock", ".sd-subtitle-wrap", ".sd-challenge", ".sd-tune"];
    const out: { name: string; x: number; y: number; w: number; h: number }[] = [];
    for (const selector of selectors) {
      const element = document.querySelector(selector);
      if (element === null) continue;
      if (element.hasAttribute("hidden")) continue;
      const style = getComputedStyle(element);
      if (style.display === "none" || style.visibility === "hidden") continue;
      const rect = element.getBoundingClientRect();
      if (rect.width === 0 || rect.height === 0) continue;
      out.push({ name: selector, x: rect.x, y: rect.y, w: rect.width, h: rect.height });
    }
    return out;
  });
}

export async function runCheck(skillRoot: string, rootArg: string): Promise<CheckResult> {
  const built = await buildPage(skillRoot, rootArg, false);
  const rootAbs = resolve(skillRoot, rootArg);
  const dist = join(skillRoot, "dist");
  mkdirSync(dist, { recursive: true });
  const htmlPath = join(dist, `${built.name}.html`);
  writeFileSync(htmlPath, built.html);
  writeFileSync(join(dist, `${built.name}.rendered.json`), built.renderedJson);
  const rendered = JSON.parse(built.renderedJson) as Rendered;
  const shotsDir = join(rootAbs, "shots");
  mkdirSync(shotsDir, { recursive: true });

  const browser = await launch();
  const cells: EvidenceCell[] = [];
  const requests: string[] = [];
  const consoleErrors: string[] = [];
  let axeViolations = 0;
  try {
    const page = await browser.newPage();
    page.on("console", (message) => {
      if (message.type() === "error") consoleErrors.push(message.text());
    });
    page.on("pageerror", (error) => consoleErrors.push(String(error)));
    page.on("request", (request) => requests.push(request.url()));
    await page.evaluateOnNewDocument(() => {
      const holder = window as unknown as { __cspViolations: string[] };
      holder.__cspViolations = [];
      document.addEventListener("securitypolicyviolation", (event) => {
        holder.__cspViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });
    await page.goto(pathToFileURL(htmlPath).href, { waitUntil: "load" });
    await page.waitForFunction(
      () => (window as unknown as { __studio?: unknown }).__studio !== undefined,
    );
    const diagnostics = await getDiagnostics(page);
    const variants = diagnostics.variants;
    const modes = diagnostics.modes;
    const stepCount = diagnostics.steps.length;
    const expectedCells = WIDTHS.length * 2 * variants.length * modes.length * stepCount;

    let domMatches = true;
    for (const width of WIDTHS) {
      await page.setViewport({
        width,
        height: width === 430 ? 900 : 1000,
        hasTouch: width === 430,
        deviceScaleFactor: 1,
      });
      for (const theme of ["light", "dark"]) {
        for (const variant of variants) {
          for (const mode of modes) {
            await call(page, "setTheme", theme);
            await call(page, "setVariant", variant);
            await call(page, "setMode", mode);
            for (let index = 0; index < stepCount; index += 1) {
              await call(page, "seekStep", index);
              await wait(120);
              const state = await getState(page);
              const shot = await page.screenshot({ type: "png" });
              const file = `${width}-${theme}-${variant}-${mode}-step${index + 1}.png`;
              writeFileSync(join(shotsDir, file), shot);
              cells.push({
                width,
                theme,
                variant,
                mode,
                step: index + 1,
                stateSha256: sha256(JSON.stringify(state)),
                shotSha256: sha256(Buffer.from(shot)),
                file,
              });
              const cell = rendered.steps.find(
                (entry) => entry.variant === variant && entry.step === index + 1,
              );
              if (cell === undefined || JSON.stringify(cell.texts) !== JSON.stringify(state.texts)) {
                domMatches = false;
              }
            }
          }
        }
      }
    }

    await call(page, "setTheme", "light");
    await call(page, "setVariant", variants[0]);
    await call(page, "seekStep", 0);
    const beforeKeys = await getState(page);
    await page.keyboard.press("ArrowRight");
    await wait(100);
    const afterRight = await getState(page);
    await page.keyboard.press("ArrowLeft");
    await wait(100);
    const afterLeft = await getState(page);
    await page.keyboard.press("d");
    await wait(80);
    const afterTheme = await getState(page);
    await page.keyboard.press("m");
    await wait(80);
    const afterSound = await getState(page);
    await page.keyboard.press("c");
    await wait(80);
    const afterCaptions = await getState(page);
    await page.keyboard.press("t");
    await wait(80);
    const afterTune = await getState(page);
    await page.keyboard.press("Space");
    await wait(80);
    const afterSpace = await getState(page);
    await page.keyboard.press("Space");
    await page.keyboard.press("d");
    await call(page, "setTheme", "light");
    const keyboardPassed =
      afterRight.step === beforeKeys.step + 1 &&
      afterLeft.step === beforeKeys.step &&
      afterTheme.theme !== beforeKeys.theme &&
      afterSound.soundOn !== afterTheme.soundOn &&
      afterCaptions.captionsOpen !== afterSound.captionsOpen &&
      afterTune.controlsOpen &&
      afterSpace.playing;

    const calloutProblems: string[] = [];
    for (let index = 0; index < stepCount; index += 1) {
      await call(page, "seekStep", index);
      await wait(80);
      const state = await getState(page);
      if (state.callouts.length > 2) {
        calloutProblems.push(`step ${index + 1}: ${state.callouts.length} callouts`);
      }
      for (let a = 0; a < state.callouts.length; a += 1) {
        const first = state.callouts[a];
        if (first === undefined) continue;
        for (let b = a + 1; b < state.callouts.length; b += 1) {
          const second = state.callouts[b];
          if (second !== undefined && intersects(inflate(first, 4), inflate(second, 4))) {
            calloutProblems.push(`step ${index + 1}: ${first.label} overlaps ${second.label}`);
          }
        }
      }
      const chrome = await chromeRects(page);
      for (const box of state.callouts) {
        for (const rect of chrome) {
          if (intersects(box, inflate(rect, 8))) {
            calloutProblems.push(`step ${index + 1}: ${box.label} intersects ${rect.name}`);
          }
        }
      }
    }
    const calloutsPassed = calloutProblems.length === 0;

    let modeSwitchPassed = true;
    const dual = modes.length > 1;
    if (dual) {
      await call(page, "setMode", modes[0]);
      await call(page, "seekStep", 1);
      await call(page, "seekTime", 0.5);
      const before = await getState(page);
      await call(page, "setMode", modes[1]);
      await wait(120);
      const after = await getState(page);
      modeSwitchPassed =
        after.step === before.step &&
        after.variant === before.variant &&
        after.theme === before.theme &&
        Math.abs(after.playhead - before.playhead) < 0.05;
      await call(page, "setMode", modes[0]);
    }
    const modeToggle = await page.evaluate(() => document.querySelector(".sd-modes") !== null);
    if (modeToggle !== dual) modeSwitchPassed = false;

    let voiceLedPassed = false;
    for (let index = 0; index < stepCount && !voiceLedPassed; index += 1) {
      await call(page, "seekStep", index);
      await wait(60);
      const state = await getState(page);
      const link = state.texts.voiceLinks[0];
      if (link === undefined || state.duration <= 0) continue;
      const at = ((link.startFraction + link.endFraction) / 2) * state.duration;
      await call(page, "seekTime", at);
      await wait(120);
      const after = await getState(page);
      voiceLedPassed = after.focus !== null && after.focus.includes(link.part);
    }

    await call(page, "seekStep", 0);
    await call(page, "setTheme", "light");
    const axeSource = readFileSync(
      join(skillRoot, "node_modules", "axe-core", "axe.min.js"),
      "utf8",
    );
    await page.evaluate((source) => {
      const script = document.createElement("script");
      script.textContent = source;
      document.head.appendChild(script);
    }, axeSource);
    const axeResult = await page.evaluate(() =>
      (window as unknown as { axe: { run: () => Promise<{ violations: unknown[] }> } }).axe.run(),
    );
    axeViolations = axeResult.violations.length;

    await page.setViewport({ width: 430, height: 900, hasTouch: true, deviceScaleFactor: 1 });
    const touch = await page.evaluate(() => {
      const coarse = window.matchMedia("(pointer: coarse)").matches;
      const nodes = [...document.querySelectorAll("button, [role='button'], input, select, a")];
      let matched = 0;
      let small = 0;
      for (const node of nodes) {
        const rect = node.getBoundingClientRect();
        const style = getComputedStyle(node);
        if (rect.width === 0 || rect.height === 0 || style.visibility === "hidden") continue;
        matched += 1;
        if (rect.width < 44 || rect.height < 44) small += 1;
      }
      return { coarse, matched, small };
    });
    const touchPassed = touch.coarse && touch.matched > 0 && touch.small === 0;

    await call(page, "seekStep", 0);
    const base = await getState(page);
    let telemetryPassed = false;
    for (const key of Object.keys(base.params)) {
      const original = base.params[key];
      if (original === undefined) continue;
      await call(page, "setSim", { [key]: original + 1 });
      await wait(60);
      const after = await getState(page);
      if (JSON.stringify(after.telemetry) !== JSON.stringify(base.telemetry)) telemetryPassed = true;
      await call(page, "setSim", { [key]: original });
      if (telemetryPassed) break;
    }

    let challengePassed = diagnostics.challenges.length > 0;
    const challenge = diagnostics.challenges[0];
    if (challenge !== undefined) {
      await call(page, "seekStep", challenge.step - 1);
      await wait(80);
      const active = await getState(page);
      if (!active.challenge.active) challengePassed = false;
      const reachable = challenge.reachable[0];
      if (reachable === undefined) {
        challengePassed = false;
      } else {
        await call(page, "setSim", reachable);
        await wait(80);
        const verified = await getState(page);
        if (!verified.challenge.verified) challengePassed = false;
      }
    }

    await page.emulateMediaFeatures([{ name: "prefers-reduced-motion", value: "reduce" }]);
    await page.reload({ waitUntil: "load" });
    await page.waitForFunction(
      () => (window as unknown as StudioWindow).__studio !== undefined,
    );
    await call(page, "seekStep", 0);
    await call(page, "setPlaying", true);
    await wait(300);
    const stillA = await page.screenshot({ type: "png" });
    await wait(500);
    const stillB = await page.screenshot({ type: "png" });
    const reducedMotionPassed = Buffer.compare(stillA, stillB) === 0;

    if (process.env["VIZ_FAULT"] === "external-request") {
      await page.evaluate(() => {
        const link = document.createElement("link");
        link.rel = "stylesheet";
        link.href = "https://example.com/planted.css";
        document.head.appendChild(link);
      });
      await wait(300);
    }
    if (process.env["VIZ_FAULT"] === "console-error") {
      await page.evaluate(() => {
        console.error("planted console error");
      });
      await wait(100);
    }
    const cspViolations = await page.evaluate(
      () => (window as unknown as { __cspViolations?: string[] }).__cspViolations ?? [],
    );

    if (process.env["VIZ_FAULT"] === "missing-cell") cells.pop();

    const manifest: EvidenceManifest = {
      sceneId: built.name,
      artifactSha256: built.artifactSha256,
      expectedCells,
      cells,
      requests,
      consoleErrors,
      cspViolations,
      axe: { violations: axeViolations },
      keyboard: { passed: keyboardPassed },
      reducedMotion: { passed: reducedMotionPassed },
      modeSwitch: { passed: modeSwitchPassed },
      voiceLed: { passed: voiceLedPassed },
      domMatches: { passed: domMatches },
      telemetry: { passed: telemetryPassed },
      challenge: { passed: challengePassed },
      touch: { matched: touch.matched, passed: touchPassed },
      callouts: { passed: calloutsPassed, problems: calloutProblems },
    };
    const problems = verifyManifest(manifest, built.artifactSha256, expectedCells);
    writeFileSync(join(rootAbs, "evidence.json"), JSON.stringify(manifest, null, 2));
    return { manifest, problems, shotsDir };
  } finally {
    await browser.close();
  }
}

async function main(): Promise<void> {
  const skillRoot = resolve(import.meta.dirname, "..");
  const rootArg = process.argv[2];
  if (rootArg === undefined) throw new Error("usage: node check/check.ts <root>");
  const result = await runCheck(skillRoot, rootArg);
  for (const problem of result.problems) console.log(problem);
  if (result.problems.length > 0) {
    console.log(`check: FAIL (${result.problems.length} problems)`);
    process.exitCode = 1;
    return;
  }
  console.log(`check: PASS (${result.manifest.cells.length} cells, ${result.shotsDir})`);
}

if (process.argv[1] !== undefined && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((error: unknown) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
