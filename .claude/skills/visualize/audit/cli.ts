import { join, resolve } from "node:path";
import { pathToFileURL } from "node:url";
import type { Explanation, Rendered } from "../kit/model/types.ts";
import { purity, renderExplanation } from "../kit/model/resolve.ts";
import { runContentAudit } from "./index.ts";

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

const root = process.argv[2];
if (root === undefined || root.trim().length === 0) {
  console.error("usage: node audit/cli.ts <example root>");
  process.exit(2);
}

const module = await import(pathToFileURL(join(resolve(root), "explanation.ts")).href);
const explanation = (module.default ?? module.explanation) as Explanation | undefined;
if (explanation === undefined) {
  console.error("audit: explanation.ts must export an Explanation as its default");
  process.exit(2);
}

let rendered: Rendered;
try {
  rendered = renderExplanation(explanation);
} catch (error) {
  console.error(`audit: ${messageOf(error)}`);
  process.exit(1);
}

const problems = [...purity(explanation), ...runContentAudit(explanation, rendered)];
if (problems.length > 0) {
  for (const problem of problems) console.log(problem);
  console.log(`content audit: ${problems.length} problem${problems.length === 1 ? "" : "s"}`);
  process.exit(1);
}
console.log("content audit: passed");
