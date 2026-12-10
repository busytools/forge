import type { ExplanationSpec, Rendered } from "../kit/model/types.ts";
import { checkArithmetic } from "./arithmetic.ts";
import { checkChallenge } from "./challenge.ts";
import { checkClaims } from "./claims.ts";
import { checkCoverage } from "./coverage.ts";
import { checkNumbers, textsOfStep } from "./numbers.ts";
import { checkSources } from "./sources.ts";

/**
 * The content audit: numbers, claims, arithmetic, coverage, sources and the
 * challenge, each returning one line per problem. An empty array means the
 * page's words hold against its own model.
 */
export function runContentAudit(explanation: ExplanationSpec, rendered: Rendered): string[] {
  const texts = rendered.steps.flatMap((step) => textsOfStep(step));
  return [
    ...checkNumbers(explanation, rendered),
    ...checkClaims(explanation, rendered),
    ...checkArithmetic(texts).problems.map((problem) => `arithmetic: ${problem}`),
    ...checkCoverage(explanation.story),
    ...checkSources(explanation, rendered),
    ...checkChallenge(explanation),
  ];
}
