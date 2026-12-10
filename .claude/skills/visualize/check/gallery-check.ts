#!/usr/bin/env node
import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, readdirSync } from "node:fs";
import { homedir } from "node:os";
import { dirname, join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import puppeteer, { type Browser, type Page } from "puppeteer-core";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = join(HERE, "..");
const GALLERY = join(ROOT, "dist", "gallery", "index.html");
const SHOTS = join(ROOT, "dist", "gallery", "shots");

const CSP =
  "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; media-src 'self' data:; font-src 'self' data:; connect-src 'none'; base-uri 'none'; form-action 'none'";

interface GalleryRow {
  id: string;
  engine: "a" | "c";
  theme: "light" | "dark";
  kind: string;
  title: string;
  selector: string;
}

interface PaletteReport {
  violations: Array<{
    kind: "3d" | "2d";
    id: string;
    property: "fill" | "stroke";
    color: string;
  }>;
  checked: number;
  scenes: number;
  svgs: number;
}

interface RowStats {
  pixels: number;
  nonBackground: number;
  colors: number;
}

function fromPath(command: string): string | null {
  const result = spawnSync("which", [command], { encoding: "utf8" });
  if (result.status !== 0) return null;
  const path = result.stdout.trim();
  return path.length > 0 && existsSync(path) ? path : null;
}

function puppeteerCacheChrome(): string | null {
  const root = join(homedir(), ".cache", "puppeteer", "chrome");
  if (!existsSync(root)) return null;
  const candidates: string[] = [];
  for (const version of readdirSync(root)) {
    const base = join(root, version);
    for (const entry of readdirSync(base, { withFileTypes: true })) {
      if (!entry.isDirectory()) continue;
      const platform = join(base, entry.name);
      candidates.push(
        join(
          platform,
          "Google Chrome for Testing.app",
          "Contents",
          "MacOS",
          "Google Chrome for Testing",
        ),
        join(platform, "chrome"),
      );
    }
  }
  return candidates.find((candidate) => existsSync(candidate)) ?? null;
}

function resolveChrome(): string {
  const ordered: Array<string | null> = [
    process.env.CHROME_PATH ?? null,
    puppeteerCacheChrome(),
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    fromPath("google-chrome"),
    fromPath("chromium"),
  ];
  for (const candidate of ordered) {
    if (candidate !== null && candidate.length > 0 && existsSync(candidate)) {
      return candidate;
    }
  }
  throw new Error(
    "No Chrome found. Set CHROME_PATH, or install Chrome or Chromium.",
  );
}

async function openPage(
  browser: Browser,
  url: string,
  errors: string[],
): Promise<Page> {
  const page = await browser.newPage();
  await page.setViewport({ width: 1600, height: 1000, deviceScaleFactor: 1 });
  page.on("pageerror", (error) => errors.push(String(error)));
  await page.goto(url, { waitUntil: "load", timeout: 60000 });
  await page.waitForFunction("window.__galleryReady === true", {
    timeout: 60000,
  });
  return page;
}

async function readPalette(page: Page): Promise<PaletteReport> {
  const report = await page.evaluate(() => {
    if (typeof window.__palette !== "function") return null;
    return window.__palette();
  });
  if (report === null) throw new Error("window.__palette is not installed");
  return report as PaletteReport;
}

async function assertCsp(page: Page): Promise<void> {
  const content = await page.$eval(
    'meta[http-equiv="Content-Security-Policy"]',
    (element) => element.getAttribute("content"),
  );
  assert.equal(content, CSP, "gallery CSP meta is not the exact contract");
}

async function rowStats(page: Page, selector: string): Promise<RowStats> {
  const element = await page.$(selector);
  if (!element) throw new Error(`row ${selector} is missing`);
  await element.scrollIntoView();
  const shot = await element.screenshot();
  const base64 = Buffer.from(shot).toString("base64");
  return page.evaluate(async (data: string) => {
    const image = new Image();
    image.src = `data:image/png;base64,${data}`;
    await image.decode();
    const canvas = document.createElement("canvas");
    canvas.width = image.naturalWidth;
    canvas.height = image.naturalHeight;
    const context = canvas.getContext("2d");
    if (!context) throw new Error("no 2d context");
    context.drawImage(image, 0, 0);
    const pixels = context.getImageData(
      0,
      0,
      canvas.width,
      canvas.height,
    ).data;
    const counts = new Map<number, number>();
    const inset = 6;
    let total = 0;
    for (let y = inset; y < canvas.height - inset; y += 1) {
      for (let x = inset; x < canvas.width - inset; x += 1) {
        const index = (y * canvas.width + x) * 4;
        const red = pixels[index] ?? 0;
        const green = pixels[index + 1] ?? 0;
        const blue = pixels[index + 2] ?? 0;
        const key = (red << 16) | (green << 8) | blue;
        counts.set(key, (counts.get(key) ?? 0) + 1);
        total += 1;
      }
    }
    let mode = 0;
    for (const count of counts.values()) {
      if (count > mode) mode = count;
    }
    return {
      pixels: total,
      nonBackground: total - mode,
      colors: counts.size,
    };
  }, base64);
}

async function assertRowsRender(
  page: Page,
  label: string,
): Promise<GalleryRow[]> {
  const rows = await page.evaluate(() => {
    if (typeof window.__galleryRows !== "function") return [];
    return window.__galleryRows();
  });
  if (rows.length === 0) throw new Error("window.__galleryRows returned none");
  for (const row of rows) {
    const stats = await rowStats(page, row.selector);
    if (stats.nonBackground < 100 || stats.colors < 3) {
      throw new Error(
        `${label}: ${row.id} is blank (${JSON.stringify(stats)})`,
      );
    }
  }
  return rows as GalleryRow[];
}

function describe(report: PaletteReport): string {
  return `${report.violations.length} violations, ${report.checked} nodes, ${report.scenes} scenes, ${report.svgs} svgs`;
}

async function main(): Promise<void> {
  if (!existsSync(GALLERY)) {
    throw new Error(
      `gallery is not built: ${GALLERY}. Run npm run gallery first.`,
    );
  }
  mkdirSync(SHOTS, { recursive: true });

  const chrome = resolveChrome();
  console.log(`chrome: ${chrome}`);
  const browser = await puppeteer.launch({
    executablePath: chrome,
    headless: true,
  });

  try {
    const cleanUrl = pathToFileURL(GALLERY).href;
    const viewports = [
      { width: 1600, height: 1000 },
      { width: 430, height: 900 },
    ];

    for (const viewport of viewports) {
      const page = await browser.newPage();
      const pageErrors: string[] = [];
      page.on("pageerror", (error) => pageErrors.push(String(error)));
      await page.setViewport({
        width: viewport.width,
        height: viewport.height,
        deviceScaleFactor: 1,
        hasTouch: viewport.width <= 430,
      });
      await page.goto(cleanUrl, { waitUntil: "load", timeout: 60000 });
      await page.waitForFunction("window.__galleryReady === true", {
        timeout: 60000,
      });
      await assertCsp(page);

      const report = await readPalette(page);
      assert.equal(
        report.violations.length,
        0,
        `clean ${viewport.width}: ${JSON.stringify(report.violations)}`,
      );
      const rows = await assertRowsRender(page, `clean ${viewport.width}`);
      assert.equal(
        pageErrors.length,
        0,
        `clean ${viewport.width}: page errors: ${pageErrors.join("; ")}`,
      );
      await page.screenshot({
        path: join(SHOTS, `clean-${viewport.width}.png`),
        fullPage: true,
      });
      console.log(
        `clean ${viewport.width}: ${describe(report)}; ${rows.length} rows non-blank`,
      );
      await page.close();
    }

    const faultErrors: string[] = [];
    const faultPage = await openPage(
      browser,
      `${cleanUrl}?fault=accent-structure`,
      faultErrors,
    );
    await assertCsp(faultPage);
    const faultReport = await readPalette(faultPage);
    if (faultReport.violations.length < 1) {
      throw new Error("fault: the planted accent was not caught");
    }
    const kinds = new Set(faultReport.violations.map((item) => item.kind));
    if (!kinds.has("3d") || !kinds.has("2d")) {
      throw new Error(
        `fault: expected one violation per engine, got ${JSON.stringify(faultReport.violations)}`,
      );
    }
    const faultRows = await assertRowsRender(faultPage, "fault");
    assert.equal(
      faultErrors.length,
      0,
      `fault: page errors: ${faultErrors.join("; ")}`,
    );
    await faultPage.screenshot({
      path: join(SHOTS, "fault-1600.png"),
      fullPage: true,
    });
    console.log(`fault: ${describe(faultReport)}; ${faultRows.length} rows`);
    for (const violation of faultReport.violations) {
      console.log(
        `fault: ${violation.kind} ${violation.id} ${violation.property} ${violation.color}`,
      );
    }
    await faultPage.close();

    console.log("gallery check: PASS");
  } finally {
    await browser.close();
  }
}

main().catch((error: unknown) => {
  console.error(error instanceof Error ? error.message : String(error));
  process.exitCode = 1;
});
