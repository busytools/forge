import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

import type { Page } from "puppeteer-core";

import { assertSceneId, sha256 } from "../build/artifact.ts";
import { buildPage } from "../build/build.ts";
import { CSP_POLICY } from "../build/csp.ts";
import type { Diagnostics, StepDiagnostic, StudioApi, StudioStateView } from "../kit/director/api.ts";
import type { EvidenceCell, EvidenceManifest, EvidenceMatrix } from "../kit/model/records.ts";
import type { Mode, Rendered, VoiceLink } from "../kit/model/types.ts";
import { EVIDENCE_THEMES, EVIDENCE_WIDTHS, verifyManifest } from "./manifest.ts";

/**
 * How long each cell lets the scene settle after its seek before the shot is
 * taken. The camera springs run for roughly a second, so the old 120 ms
 * capture held mid-flight frames and mid-flight callout geometry.
 */
const CELL_SETTLE_MS = 700;

function wait(ms: number): Promise<void> {
  return new Promise((resolveWait) => setTimeout(resolveWait, ms));
}

/** A channel difference at or below this is capture noise, not motion. */
const FRAME_NOISE = 3;

/**
 * Chrome's PNG bytes are not stable between two captures of the same frame:
 * compression differs, and a stray subpixel can shift by one. A stillness
 * check decodes both captures and allows noise below a visible threshold,
 * but no pixel may change by more than it.
 */
export async function framesEqual(left: Uint8Array, right: Uint8Array): Promise<boolean> {
  const { default: sharp } = await import("sharp");
  const [a, b] = await Promise.all([
    sharp(Buffer.from(left)).ensureAlpha().raw().toBuffer({ resolveWithObject: true }),
    sharp(Buffer.from(right)).ensureAlpha().raw().toBuffer({ resolveWithObject: true }),
  ]);
  if (a.info.width !== b.info.width || a.info.height !== b.info.height) return false;
  const pixels = a.info.width * a.info.height;
  for (let index = 0; index < pixels * 4; index += 4) {
    let delta = 0;
    for (let channel = 0; channel < 4; channel += 1) {
      delta += Math.abs((a.data[index + channel] ?? 0) - (b.data[index + channel] ?? 0));
    }
    if (delta > FRAME_NOISE * 4) return false;
  }
  return true;
}

/** A rectangle in the shot's own pixels. */
export interface ShotRect {
  x: number;
  y: number;
  w: number;
  h: number;
}

/** Where to sample a shot: the drawing's own region, minus chrome painted over it. */
export interface ColorRegion {
  rect: { x: number; y: number; width: number; height: number };
  exclude?: ShotRect[];
}

/**
 * How many distinct colours a shot samples, capped at 64. With no region the
 * whole image is sampled; a cell passes the canvas's rect and the chrome
 * boxes over it, because the full-page shot always carries the pills and
 * subtitle, so its colour count could never say the drawing was blank.
 */
export async function shotColors(png: Uint8Array, region?: ColorRegion): Promise<number> {
  const { default: sharp } = await import("sharp");
  const { data, info } = await sharp(Buffer.from(png)).ensureAlpha().raw().toBuffer({
    resolveWithObject: true,
  });
  const width = info.width;
  const height = info.height;
  const x0 = region === undefined ? 0 : Math.max(0, Math.floor(region.rect.x));
  const y0 = region === undefined ? 0 : Math.max(0, Math.floor(region.rect.y));
  const x1 = region === undefined ? width : Math.min(width, Math.ceil(region.rect.x + region.rect.width));
  const y1 = region === undefined ? height : Math.min(height, Math.ceil(region.rect.y + region.rect.height));
  const exclude = region?.exclude ?? [];
  const colors = new Set<number>();
  for (let y = y0; y < y1; y += 1) {
    for (let x = x0; x < x1; x += 2) {
      if (
        exclude.some(
          (box) => x >= box.x && x < box.x + box.w && y >= box.y && y < box.y + box.h,
        )
      ) {
        continue;
      }
      const index = (y * width + x) * 4;
      const key =
        ((data[index] ?? 0) << 16) | ((data[index + 1] ?? 0) << 8) | (data[index + 2] ?? 0);
      colors.add(key);
      if (colors.size >= 64) return 64;
    }
  }
  return colors.size;
}

/**
 * The drawing target a step resolves to. The reduced-motion check compares
 * only drawing-relevant targets: two steps that name the same reveal and
 * camera legitimately draw the same stage.
 */
export function stepDrawingTarget(step: StepDiagnostic | undefined): string | null {
  if (step === undefined) return null;
  return JSON.stringify({ reveal: step.reveal, camera: step.camera });
}

/**
 * Compare the page's own applied reveal/camera with the step's resolved
 * target when the page exposes either. The helper reports exposure
 * separately because absence here is not the same as a match: the check
 * requires both, so a page whose scene never landed the target fails even
 * when the chrome around the stage changed.
 */
export function appliedTargetMatches(
  state: unknown,
  target: { reveal: string[] | null; camera: string },
): { exposed: boolean; passed: boolean } {
  const probe: Record<string, unknown> =
    typeof state === "object" && state !== null ? (state as Record<string, unknown>) : {};
  let exposed = false;
  let passed = true;
  if (Object.prototype.hasOwnProperty.call(probe, "reveal")) {
    exposed = true;
    if (JSON.stringify(probe["reveal"]) !== JSON.stringify(target.reveal)) passed = false;
  }
  if (Object.prototype.hasOwnProperty.call(probe, "camera")) {
    const value = probe["camera"];
    const preset =
      typeof value === "string"
        ? value
        : typeof value === "object" &&
            value !== null &&
            typeof (value as Record<string, unknown>)["preset"] === "string"
          ? ((value as Record<string, unknown>)["preset"] as string)
          : null;
    // A camera the probe cannot read against the preset it resolves is not
    // comparable; the screenshot comparison still carries the step change.
    if (preset !== null) {
      exposed = true;
      if (preset !== target.camera) passed = false;
    }
  }
  return { exposed, passed };
}

async function stageShot(page: Page): Promise<Buffer> {
  const stage = await page.$(".sd-stage");
  if (stage === null) throw new Error("the page has no .sd-stage");
  return Buffer.from(await stage.screenshot({ type: "png" }));
}

function unique(values: string[]): string[] {
  return [...new Set(values)];
}

/**
 * A time inside the step at which no voice link holds the playhead: after the
 * last link when it ends before the narration does, else before the first
 * link. Null when the links cover the whole narration, so the reversion to
 * the step focus cannot be observed in that step.
 */
export function outsideWindowTime(
  links: Pick<VoiceLink, "startFraction" | "endFraction">[],
  duration: number,
): number | null {
  if (duration <= 0 || links.length === 0) return null;
  let firstStart = 1;
  let lastEnd = 0;
  for (const link of links) {
    firstStart = Math.min(firstStart, link.startFraction);
    lastEnd = Math.max(lastEnd, link.endFraction);
  }
  if (lastEnd < 1) return ((lastEnd + 1) / 2) * duration;
  if (firstStart > 0) return (firstStart / 2) * duration;
  return null;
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

export interface DomTexts {
  /** The current step pill's title attribute, which always carries the step title. */
  title: string | null;
  narration: string | null;
  callouts: string[];
  challenge: string | null;
}

/**
 * Compare the page's own text nodes with the rendered texts for one cell.
 * The challenge prompt is only drawn for a step that has one, so a step with
 * no challenge compares nothing there.
 */
export function domTextsMatch(
  texts: { title: string; narration: string; callouts: { label: string }[]; challenge: string | null },
  dom: DomTexts,
): boolean {
  return (
    dom.title === texts.title &&
    dom.narration === texts.narration &&
    JSON.stringify(dom.callouts) === JSON.stringify(texts.callouts.map((callout) => callout.label)) &&
    (texts.challenge === null || dom.challenge === texts.challenge)
  );
}

/**
 * Inside a voice link's window the playhead must name that link's part and
 * the scene focus must be exactly that one part - not the step's focus with
 * the part somewhere in it, which is what the old assertion accepted.
 */
export function voiceWindowMatches(
  voicePart: string | null,
  focus: string[] | null,
  part: string,
): boolean {
  return voicePart === part && JSON.stringify(focus) === JSON.stringify([part]);
}

/** Outside every window the voice part clears and the focus is the step's own. */
export function voiceRevertsTo(
  voicePart: string | null,
  focus: string[] | null,
  stepFocus: string[] | null,
): boolean {
  return voicePart === null && JSON.stringify(focus) === JSON.stringify(stepFocus);
}

function getDomTexts(page: Page): Promise<DomTexts> {
  return page.evaluate(() => {
    const pill = document.querySelector('.sd-step[aria-current="step"]');
    const narration = document.getElementById("sd-subtitle-text");
    const challenge = document.getElementById("sd-challenge-prompt");
    return {
      title: pill instanceof HTMLElement ? pill.getAttribute("title") : null,
      narration: narration === null ? null : narration.textContent,
      callouts: [...document.querySelectorAll(".sd-callout-chip")].map(
        (chip) => chip.textContent ?? "",
      ),
      challenge: challenge === null ? null : challenge.textContent,
    };
  });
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

/**
 * The region a cell's colour count samples: the canvas, minus the chrome and
 * callout chips painted over it. The chrome is DOM, not the drawing, and the
 * full-page shot always carries it. The excluded boxes are padded by their
 * drop shadow's reach, which paints outside the border box.
 */
const CHROME_PAD = 48;

async function stageSample(page: Page): Promise<ColorRegion> {
  return page.evaluate((pad: number) => {
    const canvas = document.getElementById("studio-canvas");
    const rect = canvas === null ? { x: 0, y: 0, width: window.innerWidth, height: window.innerHeight } : canvas.getBoundingClientRect();
    const selectors = [
      ".sd-top",
      ".sd-dock",
      ".sd-subtitle-wrap",
      ".sd-challenge",
      ".sd-tune",
      ".sd-callout-chip",
    ];
    const exclude: { x: number; y: number; w: number; h: number }[] = [];
    for (const selector of selectors) {
      for (const node of document.querySelectorAll(selector)) {
        if (node.hasAttribute("hidden")) continue;
        const style = getComputedStyle(node);
        if (style.display === "none" || style.visibility === "hidden") continue;
        const box = node.getBoundingClientRect();
        if (box.width === 0 || box.height === 0) continue;
        exclude.push({ x: box.x - pad, y: box.y - pad, w: box.width + pad * 2, h: box.height + pad * 2 });
      }
    }
    return { rect: { x: rect.x, y: rect.y, width: rect.width, height: rect.height }, exclude };
  }, CHROME_PAD);
}

/**
 * The blank-stage fault: stop the page drawing at all, so the sampled
 * canvas region is one flat colour. The canvas and callout layer are hidden
 * and the page's gradient background is flattened; without that, "nothing
 * drew" still samples a great many colours from the backdrop.
 */
async function blankStageDrawing(page: Page): Promise<void> {
  await page.evaluate(() => {
    const canvas = document.getElementById("studio-canvas");
    if (canvas !== null) canvas.style.visibility = "hidden";
    const callouts = document.querySelector(".sd-callouts");
    if (callouts instanceof HTMLElement) callouts.style.visibility = "hidden";
    // Both elements carry the gradient: the html rule paints the viewport
    // even when the body's own background-image is cleared.
    document.documentElement.style.backgroundImage = "none";
    document.body.style.backgroundImage = "none";
  });
}

export async function runCheck(skillRoot: string, rootArg: string): Promise<CheckResult> {
  const built = await buildPage(skillRoot, rootArg, false);
  const name = assertSceneId(built.name);
  const rootAbs = resolve(skillRoot, rootArg);
  const dist = join(skillRoot, "dist");
  mkdirSync(dist, { recursive: true });
  const htmlPath = join(dist, `${name}.html`);
  writeFileSync(htmlPath, built.html);
  writeFileSync(join(dist, `${name}.rendered.json`), built.renderedJson);
  const rendered = JSON.parse(built.renderedJson) as Rendered;
  const shotsDir = join(rootAbs, "shots");
  mkdirSync(shotsDir, { recursive: true });
  const pageUrl = pathToFileURL(htmlPath).href;

  // Loaded after the build on purpose: the model purity check traps
  // `process.env` while it evaluates, and the browser stack's own imports
  // read it, so the browser must not be in the process yet.
  const { launch } = await import("./browser.ts");
  const browser = await launch();
  const cells: EvidenceCell[] = [];
  const requests: string[] = [];
  const loadFailures: string[] = [];
  const consoleErrors: string[] = [];
  let axeViolations = 0;
  try {
    const page = await browser.newPage();
    page.on("console", (message) => {
      if (message.type() === "error") consoleErrors.push(message.text());
    });
    page.on("pageerror", (error) => consoleErrors.push(String(error)));
    page.on("request", (request) => requests.push(request.url()));
    page.on("requestfailed", (request) => {
      const failure = request.failure();
      loadFailures.push(`${request.url()} ${failure?.errorText ?? "failed"}`);
    });
    await page.evaluateOnNewDocument(() => {
      const holder = window as unknown as { __cspViolations: string[] };
      holder.__cspViolations = [];
      document.addEventListener("securitypolicyviolation", (event) => {
        holder.__cspViolations.push(`${event.violatedDirective} ${event.blockedURI}`);
      });
    });
    await page.goto(pageUrl, { waitUntil: "load" });
    await page.waitForFunction(
      () => (window as unknown as { __studio?: unknown }).__studio !== undefined,
    );
    const cspContent = await page.evaluate(() => {
      const meta = document.querySelector('meta[http-equiv="Content-Security-Policy"]');
      return meta === null ? "" : (meta.getAttribute("content") ?? "");
    });
    const cspPassed = cspContent === CSP_POLICY;
    const diagnostics = await getDiagnostics(page);
    const variants = diagnostics.variants;
    const modes = diagnostics.modes;
    const stepCount = diagnostics.steps.length;
    const matrix: EvidenceMatrix = {
      widths: [...EVIDENCE_WIDTHS],
      themes: [...EVIDENCE_THEMES],
      variants,
      modes,
      steps: diagnostics.steps.map((step) => step.step),
    };
    const expectedCells =
      matrix.widths.length *
      matrix.themes.length *
      matrix.variants.length *
      matrix.modes.length *
      matrix.steps.length;

    let domMatches = true;
    let domCells = 0;
    let stateCells = 0;
    let stateMatches = true;
    let modeReached = true;
    const reachedModes: Mode[] = [];
    for (const width of matrix.widths) {
      await page.setViewport({
        width,
        height: width === 430 ? 900 : 1000,
        hasTouch: width === 430,
        deviceScaleFactor: 1,
      });
      for (const theme of matrix.themes) {
        for (const variant of matrix.variants) {
          for (const mode of matrix.modes) {
            await call(page, "setTheme", theme);
            if (process.env["VIZ_FAULT"] === "stale-state") {
              // Plant a page that keeps the theme it had, so the state
              // read-back is what has to catch the lost request.
              await call(page, "setTheme", theme === "light" ? "dark" : "light");
            }
            await call(page, "setVariant", variant);
            await call(page, "setMode", mode);
            for (let index = 0; index < stepCount; index += 1) {
              await call(page, "seekStep", index);
              await wait(CELL_SETTLE_MS);
              if (process.env["VIZ_FAULT"] === "blank-stage") await blankStageDrawing(page);
              const state = await getState(page);
              if (state.mode !== mode) modeReached = false;
              else if (!reachedModes.includes(mode)) reachedModes.push(mode);
              if (
                state.step !== index ||
                state.theme !== theme ||
                state.variant !== variant ||
                state.mode !== mode
              ) {
                stateMatches = false;
              }
              stateCells += 1;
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
                settleMs: CELL_SETTLE_MS,
                colors: await shotColors(shot, await stageSample(page)),
              });
              const cell = rendered.steps.find(
                (entry) => entry.variant === variant && entry.step === index + 1,
              );
              const dom = await getDomTexts(page);
              const domCellMatches = cell !== undefined && domTextsMatch(cell.texts, dom);
              const textsMatchState =
                cell !== undefined && JSON.stringify(cell.texts) === JSON.stringify(state.texts);
              if (!domCellMatches || !textsMatchState) domMatches = false;
              domCells += 1;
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
      // The callout anchors are projections through the camera, so they move
      // with the springs; measuring them before the settle is what the judge
      // saw as mid-flight geometry.
      await wait(CELL_SETTLE_MS);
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
    let modeBefore: Mode | null = null;
    let modeAfter: Mode | null = null;
    if (dual) {
      const first = modes[0];
      const second = modes[1];
      if (first !== undefined) await call(page, "setMode", first);
      await call(page, "seekStep", 1);
      await call(page, "seekTime", 0.5);
      const before = await getState(page);
      modeBefore = before.mode;
      if (second !== undefined) await call(page, "setMode", second);
      await wait(120);
      const after = await getState(page);
      modeAfter = after.mode;
      modeSwitchPassed =
        first !== undefined &&
        second !== undefined &&
        before.mode === first &&
        after.mode === second &&
        after.step === before.step &&
        after.variant === before.variant &&
        after.theme === before.theme &&
        Math.abs(after.playhead - before.playhead) < 0.05;
      if (first !== undefined) await call(page, "setMode", first);
    }
    const modeToggle = await page.evaluate(() => document.querySelector(".sd-modes") !== null);
    if (modeToggle !== dual) modeSwitchPassed = false;
    if (!modeReached) modeSwitchPassed = false;

    let voiceLedPassed = true;
    let voiceSteps = 0;
    let voiceWindows = 0;
    let voiceLinks = 0;
    for (let index = 0; index < stepCount; index += 1) {
      await call(page, "seekStep", index);
      await wait(60);
      const state = await getState(page);
      const links = state.texts.voiceLinks;
      if (links.length === 0) continue;
      if (state.duration <= 0) {
        voiceLedPassed = false;
        continue;
      }
      voiceSteps += 1;
      voiceLinks += links.length;
      // Every link's window is exercised, not just the first: each one is a
      // claim that the playhead names its part and the focus narrows to it.
      for (const link of links) {
        const at = ((link.startFraction + link.endFraction) / 2) * state.duration;
        await call(page, "seekTime", at);
        await wait(120);
        const inside = await getState(page);
        voiceWindows += 1;
        if (!voiceWindowMatches(inside.voicePart, inside.focus, link.part)) voiceLedPassed = false;
      }
      const outside = outsideWindowTime(links, state.duration);
      if (outside !== null) {
        await call(page, "seekTime", outside);
        await wait(120);
        const after = await getState(page);
        voiceWindows += 1;
        const stepFocus = diagnostics.steps[index]?.focus ?? null;
        if (!voiceRevertsTo(after.voicePart, after.focus, stepFocus)) voiceLedPassed = false;
      }
    }
    if (voiceSteps === 0 || voiceLinks === 0) voiceLedPassed = false;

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
    let challengeSteps = 0;
    let challengeReachable = 0;
    for (const challenge of diagnostics.challenges) {
      challengeSteps += 1;
      let verifiedAny = false;
      for (const reachable of challenge.reachable) {
        challengeReachable += 1;
        await call(page, "seekStep", challenge.step - 1);
        await wait(80);
        const active = await getState(page);
        if (!active.challenge.active) challengePassed = false;
        await call(page, "setSim", reachable);
        await wait(80);
        const verified = await getState(page);
        if (verified.challenge.verified) verifiedAny = true;
      }
      if (!verifiedAny) challengePassed = false;
    }

    const driveDiagnostics = await getDiagnostics(page);

    await page.emulateMediaFeatures([{ name: "prefers-reduced-motion", value: "reduce" }]);
    await page.reload({ waitUntil: "load" });
    await page.waitForFunction(
      () => (window as unknown as StudioWindow).__studio !== undefined,
    );
    const motionDiagnostics = await getDiagnostics(page);
    // The transport stays paused: the drawing is what reduced motion freezes,
    // and the narration's progress bar and step advance are not part of that
    // claim, so comparing while playing measures the wrong thing. The hash
    // may have restored a theme and variant from the drive, so pin them.
    await call(page, "setTheme", "light");
    await call(page, "setVariant", variants[0]);
    await call(page, "setMode", modes[0]);
    await call(page, "seekStep", 0);
    await wait(CELL_SETTLE_MS);
    const stillA = await page.screenshot({ type: "png" });
    await wait(500);
    const stillB = await page.screenshot({ type: "png" });
    const reducedStill = await framesEqual(stillA, stillB);
    // Under reduce the scene is handed a zero delta every frame, so the only
    // way a step's reveal or camera can arrive is the shell's settle pass. A
    // later step whose drawing target differs must therefore move the stage;
    // the old step-zero-only stillness check passed even when it never did.
    const baseTarget = stepDrawingTarget(motionDiagnostics.steps[0]);
    let laterIndex: number | null = null;
    if (baseTarget !== null) {
      for (let index = 1; index < motionDiagnostics.steps.length; index += 1) {
        if (stepDrawingTarget(motionDiagnostics.steps[index]) !== baseTarget) {
          laterIndex = index;
          break;
        }
      }
    }
    let reducedStepChanged = true;
    let reducedExposed = false;
    let reducedExposedPassed = true;
    if (laterIndex !== null) {
      const stageBefore = await stageShot(page);
      await call(page, "seekStep", laterIndex);
      await wait(CELL_SETTLE_MS);
      const stageAfter = await stageShot(page);
      reducedStepChanged = !(await framesEqual(stageBefore, stageAfter));
      const target = motionDiagnostics.steps[laterIndex];
      if (target !== undefined) {
        const applied = appliedTargetMatches(await getState(page), target);
        reducedExposed = applied.exposed;
        // Exposure is part of the assertion: without the probe, chrome that
        // moves is all the pixel comparison sees, and a scene that never
        // landed the step's camera would still read as a changed drawing.
        if (!applied.exposed || !applied.passed) reducedExposedPassed = false;
      }
    }
    const reducedMotionPassed = reducedStill && reducedStepChanged && reducedExposedPassed;
    const reducedStep = laterIndex === null ? null : laterIndex + 1;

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
    if (process.env["VIZ_FAULT"] === "navigation") {
      // The CSP cannot govern a top-level navigation, so the launcher's host
      // resolver is what has to refuse it. The failed request is recorded.
      await page.evaluate(() => {
        window.location.href = "https://example.com/egress";
      });
      await wait(800);
      if (page.url() !== pageUrl) loadFailures.push(`navigated away: ${page.url()}`);
    }

    if (process.env["VIZ_FAULT"] === "missing-cell") cells.pop();

    const runtimeIssues = unique(
      [...diagnostics.runtimeIssues, ...driveDiagnostics.runtimeIssues, ...motionDiagnostics.runtimeIssues]
        .map((issue) => `${issue.kind} ${issue.label}: ${issue.message}`),
    );
    const compileErrors = unique(
      [...diagnostics.compileErrors, ...driveDiagnostics.compileErrors, ...motionDiagnostics.compileErrors]
        .map((error) => `${error.label}: ${error.message}`),
    );

    const manifest: EvidenceManifest = {
      sceneId: name,
      pageUrl,
      artifactSha256: built.artifactSha256,
      expectedCells,
      matrix,
      cells,
      requests: unique(requests),
      loadFailures: unique(loadFailures),
      consoleErrors: unique(consoleErrors),
      cspViolations,
      csp: { policy: cspContent, passed: cspPassed },
      diagnostics: { compileErrors, runtimeIssues },
      axe: { violations: axeViolations },
      keyboard: { passed: keyboardPassed },
      reducedMotion: {
        passed: reducedMotionPassed,
        still: reducedStill,
        stepChanged: reducedStepChanged,
        step: reducedStep,
        exposed: reducedExposed,
      },
      modeSwitch: {
        passed: modeSwitchPassed,
        before: modeBefore,
        after: modeAfter,
        requested: [...modes],
        reached: reachedModes,
      },
      stateMatches: { passed: stateMatches, cells: stateCells },
      voiceLed: {
        passed: voiceLedPassed,
        steps: voiceSteps,
        windows: voiceWindows,
        links: voiceLinks,
      },
      domMatches: { passed: domMatches, cells: domCells },
      telemetry: { passed: telemetryPassed },
      challenge: { passed: challengePassed, steps: challengeSteps, reachable: challengeReachable },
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
