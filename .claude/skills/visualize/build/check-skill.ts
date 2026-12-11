import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";

const skillRoot = resolve(import.meta.dirname, "..");
const text = readFileSync(join(skillRoot, "SKILL.md"), "utf8");
const frontmatter = /^---\n([\s\S]*?)\n---\n/.exec(text)?.[1];
if (frontmatter === undefined) throw new Error("SKILL.md has no frontmatter");
const name = /^name:\s*(.+)$/m.exec(frontmatter)?.[1]?.trim();
const description = /^description:\s*"([\s\S]*?)"\s*$/m.exec(frontmatter)?.[1];
if (name !== "visualize") throw new Error(`SKILL.md name is ${String(name)}, not visualize`);
if (description === undefined) throw new Error("SKILL.md has no quoted description");
for (const required of ["visualize", "2D", "3D", "not for a prose explanation"]) {
  if (!description.includes(required)) {
    throw new Error(`SKILL.md description is missing ${JSON.stringify(required)}`);
  }
}
if (frontmatter.includes("disable-model-invocation")) {
  throw new Error("SKILL.md must stay model-invocable");
}
console.log("skill: frontmatter OK (model-invocable, triggers and non-trigger present)");
