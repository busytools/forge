import { createHash } from "node:crypto";
import { readFileSync } from "node:fs";
import { join } from "node:path";

import { CSP_POLICY } from "./csp.ts";

export function sha256(data: string | Buffer): string {
  return createHash("sha256").update(data).digest("hex");
}

/** Replace each `${font("name")}` in the chrome CSS with that font's base64 bytes. */
export function substituteFonts(css: string, fontDir: string): string {
  const missing: string[] = [];
  const replaced = css.replace(/\$\{font\("([^"]+)"\)\}/g, (_match, name: string) => {
    try {
      return readFileSync(join(fontDir, name)).toString("base64");
    } catch {
      missing.push(name);
      return "";
    }
  });
  if (missing.length > 0) throw new Error(`missing fonts: ${missing.join(", ")}`);
  return replaced;
}

const ASSET_PATTERNS: [RegExp, string][] = [
  [/\bsrc\s*=\s*["']?(?:\/\/|https?:)/i, "remote src"],
  [/\b(?:href|xlink:href)\s*=\s*["']?(?:\/\/|https?:)/i, "remote href"],
  [/\bsrcset\s*=\s*["']?[^"'>]*?(?:\/\/|https?:)/i, "remote srcset"],
  [/<meta[^>]+http-equiv\s*=\s*["']?refresh/i, "meta refresh"],
  [/@import\s+(?:url\(\s*)?["']?(?:\/\/|https?:)/i, "remote @import"],
  [/url\(\s*["']?(?:\/\/|https?:)/i, "remote css url"],
  [/\bimport\s*\(\s*["']https?:/i, "remote dynamic import"],
  [/\bfetch\s*\(\s*["']https?:/i, "remote fetch"],
  [/\bnew\s+WebSocket\b/, "WebSocket"],
  [/\bXMLHttpRequest\b/, "XMLHttpRequest"],
  [/\b(?:window|document|top|parent|self)\.location(?:\.href)?\s*=\s*["'`]/i, "location assignment"],
  [/(?<![\w.$])location(?:\.href)?\s*=\s*["'`]/, "location assignment"],
  // A script can hold `window.location` in another name first; the declaration
  // and the href assignment are the two sinks that makes reachable.
  [/\b(?:const|let|var)\s+[A-Za-z_$][\w$]*\s*=\s*(?:(?:window|document|top|parent|self)\.)?location(?![\w.])/i, "location alias"],
  [/\.href\s*=\s*["'`](?:\/\/|https?:)/i, "location assignment"],
  [/\blocation\.(?:assign|replace)\s*\(/i, "location navigation"],
  [/\.(?:assign|replace)\s*\(\s*["'`](?:\/\/|https?:)/i, "location navigation"],
  [/\b(?:window|top|parent|self)\.open\s*\(/i, "window.open"],
  [/(?<![\w.$])open\s*\(\s*["'`](?:\/\/|https?:)/i, "window.open"],
  [/\baudio\s*:\s*["'`](?:https?:|\/\/)/i, "remote clip"],
  [/\bnew\s+Function\b/, "new Function"],
  [/(?<![\w.$])eval\s*\(/, "eval"],
];

/**
 * Fail a page that could load anything from off the page, navigate away from
 * itself, or compile code at runtime. The CSP governs subresources but not a
 * top-level navigation, so the navigation sinks are checked here too.
 */
export function scanPage(html: string): string[] {
  const problems: string[] = [];
  for (const [pattern, label] of ASSET_PATTERNS) {
    if (pattern.test(html)) problems.push(`asset scan: ${label}`);
  }
  return problems;
}

/**
 * A `<style>` element ends at the first `</style`; a lesson stylesheet that
 * carries one (or an HTML comment opener) would break out of the element.
 */
export function styleBreakout(css: string): string | null {
  if (/<\/style/i.test(css)) return 'the lesson style.css contains "</style"';
  if (css.includes("<!--")) return 'the lesson style.css contains "<!--"';
  return null;
}

const SCENE_ID = /^[a-z0-9][a-z0-9-]*$/;

/**
 * The one place a sceneId becomes a path segment (`dist/<id>.html`,
 * `build/.gen/<id>/`). The story validator already refuses a name outside the
 * pattern; this guard repeats that check at each path use so a separator or
 * `..` can never escape the directory even if a caller skips the validator.
 */
export function assertSceneId(value: string): string {
  if (!SCENE_ID.test(value) || value.includes("/") || value.includes("\\") || value.includes("..")) {
    throw new Error(
      `sceneId "${value}" is not a safe path segment; it must be lowercase letters, digits and hyphens`,
    );
  }
  return value;
}

export function escapeHtml(text: string): string {
  return text
    .replaceAll("&", "&amp;")
    .replaceAll("<", "&lt;")
    .replaceAll(">", "&gt;")
    .replaceAll('"', "&quot;")
    .replaceAll("'", "&#39;");
}

/** An inline script must not be closed by a `</script` inside a string. */
export function escapeScript(script: string): string {
  return script.replace(/<\/script/gi, "<\\/script");
}

export function pageHtml(options: { title: string; css: string; script: string }): string {
  return `<!doctype html>
<html lang="en" data-theme="light">
<head>
<meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<meta http-equiv="Content-Security-Policy" content="${CSP_POLICY}">
<title>${escapeHtml(options.title)}</title>
<style>${options.css.replace(/<\/style/gi, "<\\/style")}</style>
</head>
<body data-theme="light">
<div id="app"></div>
<script>${escapeScript(options.script)}</script>
</body>
</html>
`;
}
