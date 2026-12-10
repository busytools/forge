import { spawnSync } from "node:child_process";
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

function fromPath(command: string): string | null {
  const result = spawnSync("which", [command], { encoding: "utf8" });
  if (result.status !== 0) return null;
  const path = result.stdout.trim();
  return path.length > 0 && existsSync(path) ? path : null;
}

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
  for (const command of ["google-chrome", "chromium"]) {
    const resolved = fromPath(command);
    if (resolved !== null) return resolved;
  }
  for (const candidate of SYSTEM_CANDIDATES) {
    if (existsSync(candidate)) return candidate;
  }
  throw new Error("no Chrome or Chromium found; set CHROME_PATH");
}

/**
 * Launch headless Chromium for both checks. No file-access flag: the page
 * loads only what it inlines. `--enable-unsafe-swiftshader` is what gives the
 * 3D scenes a WebGL2 context in headless mode; without it the renderer fails
 * to create one. `--host-resolver-rules=MAP * ~NOTFOUND` is the egress gate:
 * every non-local hostname resolves to nothing, so the CSP's blind spot - a
 * top-level navigation - cannot reach the network either. `file:` URLs and
 * inline `data:` URLs are unaffected.
 */
export function launch(): Promise<Browser> {
  return puppeteer.launch({
    executablePath: resolveChrome(),
    headless: true,
    args: [
      "--hide-scrollbars",
      "--enable-unsafe-swiftshader",
      "--host-resolver-rules=MAP * ~NOTFOUND",
    ],
  });
}
