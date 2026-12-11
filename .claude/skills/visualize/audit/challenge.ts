import type { ExplanationSpec, Fact, Params, Sim, Story } from "../kit/model/types.ts";
import { matchesFact } from "../kit/model/facts.ts";
import { renderText } from "../kit/model/slots.ts";
import {
  isIllustrative,
  numbersIn,
  printedForm,
  sourceFacts,
  type PrintedNumber,
} from "./numbers.ts";

function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

function backed(
  sim: Sim,
  printed: PrintedNumber,
  allow: { value: number; unit: Fact["unit"] }[],
  sources: { fact: Fact }[],
  illustrative: string[],
  text: string,
): boolean {
  if (Object.values(sim).some((value) => matchesFact(printed, value))) return true;
  if (allow.some((entry) => matchesFact(printed, entry))) return true;
  if (sources.some((source) => matchesFact(printed, source.fact))) return true;
  return isIllustrative(printed, illustrative, text);
}

/**
 * Why a declared reachable set is one the reader cannot produce, or none.
 * Every key must be a control id set within its slider's range, or a value a
 * variant's defaults actually start from; a set outside that proves nothing
 * about what the reader can do.
 */
function unreachable(story: Story, step: number, reach: Params): string[] {
  const problems: string[] = [];
  for (const [key, value] of Object.entries(reach)) {
    const control = story.controls.find((entry) => entry.id === key);
    if (control !== undefined) {
      // NaN bounds make every comparison false, so the range test below
      // would pass vacuously; the control itself has to be usable first.
      if (
        !Number.isFinite(control.min) ||
        !Number.isFinite(control.max) ||
        control.min > control.max
      ) {
        problems.push(
          `challenge: step ${step} reaches "${key}" through control "${control.id}", whose bounds ${control.min} to ${control.max} are unusable`,
        );
        continue;
      }
      if (!Number.isFinite(value) || value < control.min || value > control.max) {
        problems.push(
          `challenge: step ${step} reaches "${key}" at ${value}, outside its control's ${control.min} to ${control.max}`,
        );
      }
      continue;
    }
    const isDefault = story.variants.some((variant) => key in variant.defaults);
    if (!isDefault) {
      problems.push(
        `challenge: step ${step} reaches "${key}", which is neither a control nor a variant default; a reader cannot produce that set`,
      );
      continue;
    }
    const start = story.variants.some((variant) => variant.defaults[key] === value);
    if (!start) {
      problems.push(
        `challenge: step ${step} reaches "${key}" at ${value}, which no variant starts from and no control can move it to`,
      );
    }
  }
  return problems;
}

/**
 * The try-it challenge: unsolved at every variant's defaults, solvable by at
 * least one declared reachable param set the reader can produce, and every
 * number its success text prints backed by the model at the set that solves
 * it (or by an allow value or a source value).
 */
export function checkChallenge(explanation: ExplanationSpec): string[] {
  const problems: string[] = [];
  const story = explanation.story;
  const steps = story.steps.filter((step) => step.tryOut !== undefined);
  if (steps.length === 0) {
    problems.push("challenge: no try-it challenge; a page should end on something the reader can try");
    return problems;
  }
  const sources = sourceFacts(story);
  for (const step of steps) {
    const tryOut = step.tryOut;
    if (tryOut === undefined) continue;
    if (tryOut.reachable.length === 0) {
      problems.push(`challenge: step ${step.step} declares no reachable sets; the check cannot be proven reachable`);
    }
    for (const reach of tryOut.reachable) {
      problems.push(...unreachable(story, step.step, reach));
    }
    let solved = false;
    for (const variant of story.variants) {
      const defaults = { ...variant.defaults };
      try {
        const sim = explanation.simModel({ ...defaults }, variant.name, step.at ?? 0);
        if (tryOut.check(sim, defaults, variant.name) === true) {
          problems.push(`challenge: the try-it is already true at the defaults of variant ${variant.name}; a challenge must start unsolved`);
        }
      } catch (error) {
        problems.push(`challenge: the check threw at the defaults of variant ${variant.name}: ${messageOf(error)}`);
      }
      for (const reach of tryOut.reachable) {
        const params = { ...variant.defaults, ...reach };
        let sim: Sim;
        let holds = false;
        try {
          sim = explanation.simModel({ ...params }, variant.name, step.at ?? 0);
          holds = tryOut.check(sim, params, variant.name) === true;
        } catch (error) {
          problems.push(`challenge: the check threw at ${JSON.stringify(reach)} for variant ${variant.name}: ${messageOf(error)}`);
          continue;
        }
        if (!holds) continue;
        solved = true;
        const success = renderText(tryOut.success, sim).text;
        for (const printed of numbersIn(success)) {
          if (backed(sim, printed, story.allow, sources, story.illustrative, success)) continue;
          problems.push(
            `challenge: the success text "${success}" prints "${printedForm(printed)}", ` +
              `which matches no fact for variant ${variant.name} at ${JSON.stringify(reach)}`,
          );
        }
      }
    }
    if (!solved) {
      problems.push(`challenge: no reachable set satisfies the try-it on step ${step.step}; widen the controls or lower the threshold`);
    }
  }
  return problems;
}
