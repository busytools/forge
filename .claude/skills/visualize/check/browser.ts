import { existsSync, readdirSync } from "node:fs";
import { homedir } from "node:os";
import { join } from "node:path";

import puppeteer, { type Browser } from "puppeteer-core";

const SYSTEM_CANDIDATES = [
  "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
  "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
  "/usr/bin/google-chrome",
  "/usr/bin/google-chrome-stable",
  "/usr/bin/chromium",
  "/usr/bin/chromium-browser",
];

/**
 * Resolve a Chromium binary: $CHROME_PATH first, then the puppeteer cache,
 * then the usual system installs. A missing browser fails by name; nothing
 * is downloaded.
 */
export function resolveChrome(): string {
  const fromEnv = process.env["CHROME_PATH"];
  if (fromEnv !== undefined && fromEnv.length > 0) {
    if (existsSync(fromEnv)) return fromEnv;
    throw new Error(`CHROME_PATH points at ${fromEnv}, which does not exist`);
  }
  const cache = join(homedir(), ".cache", "puppeteer", "chrome");
  if (existsSync(cache)) {
    for (const dir of readdirSync(cache).sort()) {
      for (const layout of ["chrome-mac-arm64", "chrome-mac-x64", "chrome-mac"]) {
        const binary = join(
          cache,
          dir,
          layout,
          "Google Chrome for Testing.app",
          "Contents",
          "MacOS",
          "Google Chrome for Testing",
        );
        if (existsSync(binary)) return binary;
      }
    }
  }
  for (const candidate of SYSTEM_CANDIDATES) {
    if (existsSync(candidate)) return candidate;
  }
  throw new Error("no Chrome or Chromium found; set CHROME_PATH");
}

/**
 * Launch headless Chromium. No file-access flag: the page loads only what it
 * inlines. `--enable-unsafe-swiftshader` is what gives the 3D scenes a WebGL2
 * context in headless mode; without it the renderer fails to create one.
 */
export function launch(): Promise<Browser> {
  return puppeteer.launch({
    executablePath: resolveChrome(),
    headless: true,
    args: ["--no-sandbox", "--hide-scrollbars", "--enable-unsafe-swiftshader"],
  });
}
