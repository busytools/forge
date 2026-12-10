import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";

import type { ExplanationSpec } from "../kit/model/types.ts";
import {
  assertSceneId,
  pageHtml,
  scanPage,
  sha256,
  styleBreakout,
  substituteFonts,
} from "./artifact.ts";
import { bundlePage, hasScenesFile } from "./bundle.ts";
import { prepare } from "./rendered.ts";

export interface BuiltPage {
  name: string;
  html: string;
  renderedJson: string;
  artifactSha256: string;
}

/**
 * Build one explanation root into a single self-contained page: the model,
 * story and scenes bundled into one inline script, the chrome CSS with the
 * fonts inlined, the voice clips as data URLs, and the CSP meta.
 */
export async function buildPage(
  skillRoot: string,
  rootArg: string,
  draft: boolean,
): Promise<BuiltPage> {
  const rootAbs = resolve(skillRoot, rootArg);
  const module = (await import(pathToFileURL(join(rootAbs, "explanation.ts")).href)) as {
    default: ExplanationSpec;
  };
  const spec = module.default;
  const name = assertSceneId(spec.story.sceneId);
  const { rendered, clips } = prepare(rootAbs, spec, draft);
  const script = bundlePage(skillRoot, name, rootAbs, hasScenesFile(rootAbs), clips !== null);
  const css = substituteFonts(
    readFileSync(join(skillRoot, "kit", "director", "chrome.css"), "utf8"),
    join(skillRoot, "kit", "director", "fonts"),
  );
  const lessonStyle = join(rootAbs, "style.css");
  let style = css;
  if (existsSync(lessonStyle)) {
    const lesson = readFileSync(lessonStyle, "utf8");
    const breakout = styleBreakout(lesson);
    if (breakout !== null) throw new Error(`asset scan: ${breakout}`);
    style = `${css}\n${lesson}`;
  }
  let html = pageHtml({ title: spec.story.title, css: style, script });
  const fault = process.env["VIZ_FAULT"];
  if (fault === "timestamp") {
    html = html.replace("<body", `<!-- built ${Date.now()} -->\n<body`);
  }
  if (fault === "remote-asset") {
    html = html.replace(
      "<body",
      '<link rel="stylesheet" href="https://example.com/remote.css">\n<body',
    );
  }
  const problems = scanPage(html);
  if (problems.length > 0) {
    throw new Error(`asset scan failed:\n${problems.join("\n")}`);
  }
  return { name, html, renderedJson: JSON.stringify(rendered, null, 2), artifactSha256: sha256(html) };
}

async function main(): Promise<void> {
  const skillRoot = resolve(import.meta.dirname, "..");
  const args = process.argv.slice(2);
  const rootArg = args.find((arg) => !arg.startsWith("--"));
  if (rootArg === undefined) {
    throw new Error("usage: node build/build.ts <root> [--draft] [--check-repro]");
  }
  const draft = args.includes("--draft");
  const first = await buildPage(skillRoot, rootArg, draft);
  if (args.includes("--check-repro")) {
    await new Promise((resolveWait) => setTimeout(resolveWait, 2));
    const second = await buildPage(skillRoot, rootArg, draft);
    if (first.html !== second.html) {
      console.log(`build: NOT reproducible for ${first.name}`);
      process.exitCode = 1;
      return;
    }
    console.log(`build: reproducible (${first.artifactSha256.slice(0, 12)})`);
    return;
  }
  const dist = join(skillRoot, "dist");
  mkdirSync(dist, { recursive: true });
  writeFileSync(join(dist, `${first.name}.html`), first.html);
  writeFileSync(join(dist, `${first.name}.rendered.json`), first.renderedJson);
  console.log(
    `build: wrote dist/${first.name}.html (${Buffer.byteLength(first.html)} bytes, sha256 ${first.artifactSha256.slice(0, 12)})`,
  );
}

if (process.argv[1] !== undefined && import.meta.url === pathToFileURL(process.argv[1]).href) {
  main().catch((error: unknown) => {
    console.error(error instanceof Error ? error.message : String(error));
    process.exitCode = 1;
  });
}
