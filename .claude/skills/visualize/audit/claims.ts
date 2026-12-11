import type { ExplanationSpec, Rendered } from "../kit/model/types.ts";
import { renderText } from "../kit/model/slots.ts";

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function normalize(text: string): string {
  return text.toLowerCase().replace(/\s+/g, " ").trim();
}

/**
 * Every declared claim must be the sentence a reader actually sees on its
 * own step: the claim text goes through the same slot pass as the narration,
 * then must appear in that step's narration for every variant. Its test must
 * also pass against every variant's model. A claim that names a step with no
 * rendered variant, fails to resolve, throws, or is false in one variant is
 * a problem.
 */
export function checkClaims(explanation: ExplanationSpec, rendered: Rendered): string[] {
  const problems: string[] = [];
  const story = explanation.story;
  if (story.claims.length === 0) {
    problems.push("claims: none declared; pair each cause-and-effect sentence with a test against the model");
    return problems;
  }
  for (const claim of story.claims) {
    for (const variant of story.variants) {
      const step = rendered.steps.find(
        (candidate) => candidate.step === claim.step && candidate.variant === variant.name,
      );
      if (step === undefined) {
        problems.push(`claims: "${claim.text}" names step ${claim.step}, which has no rendered variant ${variant.name}`);
        continue;
      }
      let said: string;
      try {
        said = renderText(claim.text, step.sim).text;
      } catch (error) {
        problems.push(`claims: "${claim.text}" does not resolve for variant ${variant.name}: ${messageOf(error)}`);
        continue;
      }
      if (!normalize(step.texts.narration).includes(normalize(said))) {
        problems.push(
          `claims: "${said}" is not on step ${claim.step}'s narration word for word for variant ${variant.name}; ` +
            "a claim must be the sentence the reader sees",
        );
      }
      let holds = false;
      try {
        holds = claim.test(step.sim, step.params, variant.name) === true;
      } catch (error) {
        problems.push(`claims: "${claim.text}" threw for variant ${variant.name}: ${messageOf(error)}`);
        continue;
      }
      if (!holds) problems.push(`claims: "${claim.text}" is false for variant ${variant.name} by the model`);
    }
  }
  return problems;
}
