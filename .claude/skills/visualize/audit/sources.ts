import type { ExplanationSpec, Rendered } from "../kit/model/types.ts";
import { matchesFact } from "../kit/model/facts.ts";
import { numbersIn, printedForm, sourceFacts, textsOfStep } from "./numbers.ts";

/**
 * Every number a reader sees is either model-backed (a fact of that step and
 * variant, or an allow value) or an external fact. An external fact must
 * name a source entry with its value, or be declared illustrative by a
 * phrase that carries the number and appears in the same text. Source
 * entries themselves must be named: an id and a label.
 */
export function checkSources(explanation: ExplanationSpec, rendered: Rendered): string[] {
  const problems: string[] = [];
  const story = explanation.story;

  const ids = new Set<string>();
  for (const source of story.sources) {
    if (source.id.trim().length === 0) problems.push("sources: a source entry has no id");
    else if (ids.has(source.id)) problems.push(`sources: the source id "${source.id}" is used twice`);
    else ids.add(source.id);
    if (source.label.trim().length === 0) {
      problems.push(`sources: source "${source.id}" has no label; name the source`);
    }
    if (source.value !== undefined && !Number.isFinite(source.value.value)) {
      problems.push(`sources: source "${source.id}" has a non-finite value`);
    }
  }
  for (const phrase of story.illustrative) {
    if (phrase.trim().length === 0) problems.push("sources: an illustrative entry is empty");
  }

  const allow = story.allow;
  const sources = sourceFacts(story);
  const seen = new Set<string>();
  for (const step of rendered.steps) {
    const facts = Object.values(step.sim);
    for (const { where, text } of textsOfStep(step)) {
      for (const printed of numbersIn(text)) {
        if (facts.some((value) => matchesFact(printed, value))) continue;
        if (allow.some((entry) => matchesFact(printed, entry))) continue;
        if (sources.some((source) => matchesFact(printed, source.fact))) continue;
        const illustrative = story.illustrative.some(
          (phrase) => phrase.includes(printed.raw) && text.toLowerCase().includes(phrase.toLowerCase()),
        );
        if (illustrative) continue;
        const key = `${where}:${printed.raw}:${printed.at}`;
        if (seen.has(key)) continue;
        seen.add(key);
        problems.push(
          `sources: "${printedForm(printed)}" in step ${step.step} variant ${step.variant} is an external fact ` +
            "with no source entry and is not illustrative; add a sources[] entry with its value, or declare it illustrative",
        );
      }
    }
  }
  return problems;
}
