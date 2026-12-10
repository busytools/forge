#!/usr/bin/env node
import { build } from "esbuild";
import { mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const HERE = dirname(fileURLToPath(import.meta.url));
const ROOT = join(HERE, "..");
const OUT = join(ROOT, "dist", "gallery");

const CSP =
  "default-src 'none'; script-src 'self' 'unsafe-inline'; style-src 'self' 'unsafe-inline'; img-src 'self' data:; media-src 'self' data:; font-src 'self' data:; connect-src 'none'; base-uri 'none'; form-action 'none'";

const FONTS: ReadonlyArray<{
  family: string;
  file: string;
  weight: string;
}> = [
  { family: "Studio Sans", file: "manrope-latin.woff2", weight: "400 700" },
  {
    family: "Studio Mono",
    file: "ibm-plex-mono-latin-500.woff2",
    weight: "500",
  },
];

function fontFaces(): string {
  return FONTS.map((font) => {
    const bytes = readFileSync(
      join(ROOT, "kit", "director", "fonts", font.file),
    ).toString("base64");
    return `@font-face{font-family:"${font.family}";font-style:normal;font-weight:${font.weight};font-display:block;src:url(data:font/woff2;base64,${bytes}) format("woff2");}`;
  }).join("\n");
}

async function main(): Promise<void> {
  mkdirSync(OUT, { recursive: true });

  await build({
    entryPoints: [join(ROOT, "kit", "gallery", "gallery.ts")],
    outfile: join(OUT, "gallery.js"),
    bundle: true,
    format: "iife",
    target: "es2022",
    platform: "browser",
    minify: true,
    sourcemap: false,
    logLevel: "info",
  });

  const template = readFileSync(
    join(ROOT, "kit", "gallery", "gallery.html"),
    "utf8",
  );
  if (!template.includes(`content="${CSP}"`)) {
    throw new Error("gallery.html does not carry the exact CSP meta");
  }
  const html = template.replace("<!--FONTS-->", fontFaces());
  writeFileSync(join(OUT, "index.html"), html);
  console.log(`gallery: wrote ${join(OUT, "index.html")}`);
  console.log(`gallery: wrote ${join(OUT, "gallery.js")}`);
}

await main();
