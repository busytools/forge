import { buildSync } from "esbuild";
import { existsSync, mkdirSync, rmSync, writeFileSync } from "node:fs";
import { join, relative } from "node:path";

import { assertSceneId } from "./artifact.ts";

/**
 * Generate the page entry for one explanation root and bundle it with the
 * shell, the model and the scenes into one inline script. The entry is the
 * only place that names a specific example.
 */
export function bundlePage(
  skillRoot: string,
  name: string,
  rootAbs: string,
  hasScenes: boolean,
  hasVoice: boolean,
): string {
  // The generated entry is per process: two checks may build the same scene
  // id at once (a test file and a gate, say), and a shared entry file would
  // let one rewrite the file while the other's esbuild reads it.
  const genDir = join(skillRoot, "build", ".gen", `${assertSceneId(name)}-${process.pid}`);
  mkdirSync(genDir, { recursive: true });
  const spec = (path: string): string => {
    const rel = relative(genDir, path).replaceAll("\\", "/");
    return JSON.stringify(rel.startsWith(".") ? rel : `./${rel}`);
  };
  const lines: string[] = [
    `import { mount } from ${spec(join(skillRoot, "app", "app.ts"))};`,
    `import spec from ${spec(join(rootAbs, "explanation.ts"))};`,
  ];
  if (process.env["VIZ_FAULT"] === "blank-stage") {
    // The blank-stage fault is a page whose scenes are empty: each one
    // mounts, draws no primitive, and says so. A capture of a page whose
    // scenes have nothing to draw is what the check's drawn-count guard has
    // to fail on; hiding the canvas would only fake the shot.
    lines.push(`const emptyScene = {`);
    lines.push(`  PRIMITIVES: [],`);
    lines.push(`  mount() {`);
    lines.push(`    return {`);
    lines.push(`      setFocus() {}, setReveal() {}, setCamera() {}, resetCamera() {},`);
    lines.push(`      setTheme() {}, resize() {}, getCalloutPos() { return null; },`);
    lines.push(`      update() {}, dispose() {}, drawn() { return 0; },`);
    lines.push(`    };`);
    lines.push(`  },`);
    lines.push(`};`);
    lines.push(
      `const scenes = Object.fromEntries((spec.story.modes ?? []).map((mode) => [mode, emptyScene]));`,
    );
  } else if (hasScenes) {
    lines.push(`import scenes from ${spec(join(rootAbs, "scenes.ts"))};`);
  } else {
    lines.push(`const scenes = (spec as { scenes?: Record<string, unknown> }).scenes ?? {};`);
  }
  if (hasVoice) {
    lines.push(`import clips from ${spec(join(rootAbs, "voice.json"))};`);
  } else {
    lines.push(`const clips = null;`);
  }
  lines.push(`const root = document.getElementById("app");`);
  lines.push(`if (root === null) throw new Error("missing #app root");`);
  lines.push(`mount({ ...spec, scenes }, clips, root);`);
  const entry = join(genDir, "entry.ts");
  writeFileSync(entry, lines.join("\n"));

  try {
    const result = buildSync({
      entryPoints: [entry],
      bundle: true,
      write: false,
      format: "iife",
      platform: "browser",
      target: ["es2022"],
      minify: true,
      sourcemap: false,
      logLevel: "silent",
      loader: { ".json": "json" },
    });
    const output = result.outputFiles[0];
    if (output === undefined) throw new Error("esbuild produced no output");
    return output.text;
  } finally {
    rmSync(genDir, { recursive: true, force: true });
  }
}

export function hasScenesFile(rootAbs: string): boolean {
  return existsSync(join(rootAbs, "scenes.ts"));
}
