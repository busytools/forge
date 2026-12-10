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
  [/\bsrc\s*=\s*["']https?:/i, "remote src"],
  [/\bhref\s*=\s*["']https?:/i, "remote href"],
  [/\bimport\s*\(\s*["']https?:/i, "remote dynamic import"],
  [/\bfetch\s*\(\s*["']https?:/i, "remote fetch"],
  [/\bnew\s+WebSocket\b/, "WebSocket"],
  [/\bXMLHttpRequest\b/, "XMLHttpRequest"],
  [/\bnew\s+Function\b/, "new Function"],
  [/(?<![\w.$])eval\s*\(/, "eval"],
];

/** Fail a page that could load anything from off the page or compile code at runtime. */
export function scanPage(html: string): string[] {
  const problems: string[] = [];
  for (const [pattern, label] of ASSET_PATTERNS) {
    if (pattern.test(html)) problems.push(`asset scan: ${label}`);
  }
  return problems;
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
<style>${options.css}</style>
</head>
<body data-theme="light">
<div id="app"></div>
<script>${escapeScript(options.script)}</script>
</body>
</html>
`;
}
