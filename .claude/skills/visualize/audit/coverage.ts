import type { Story } from "../kit/model/types.ts";

/**
 * The coverage audit: the topic list names its source, carries at least four
 * core topics, places every topic at a step, the challenge or deferred, gives
 * a deferred core topic a why and an about mention, and teaches at least
 * three quarters of the core topics.
 */
export function checkCoverage(story: Story): string[] {
  const problems: string[] = [];
  const coverage = story.coverage;
  if (coverage.source.trim().length === 0) {
    problems.push("coverage: name the source of the topic list (a manual, a textbook, a reference page)");
  }
  if (coverage.topics.length === 0) {
    problems.push("coverage: no topic list; write down what the subject teaches before building");
    return problems;
  }

  const core = coverage.topics.filter((topic) => topic.core !== false);
  if (core.length < 4) {
    problems.push(`coverage: only ${core.length} core topic${core.length === 1 ? "" : "s"}; a subject worth a page has at least four`);
  }

  const stepNumbers = new Set(story.steps.map((step) => step.step));
  for (const topic of coverage.topics) {
    if (topic.where === "deferred") {
      if (topic.why === undefined || topic.why.trim().length === 0) {
        problems.push(`coverage: "${topic.topic}" is deferred without a reason`);
      }
      if (topic.core !== false && !story.about.toLowerCase().includes(topic.topic.toLowerCase())) {
        problems.push(`coverage: core topic "${topic.topic}" is deferred but the about text does not say so`);
      }
      continue;
    }
    if (topic.where === "challenge") continue;
    const match = /^step:(\d+)$/.exec(topic.where);
    if (match === null || !stepNumbers.has(Number(match[1]))) {
      problems.push(`coverage: "${topic.topic}" is placed at "${topic.where}", which is not on the page (step:N, challenge or deferred)`);
    }
  }

  const taught = core.filter((topic) => topic.where !== "deferred").length;
  if (core.length > 0 && taught / core.length < 0.75) {
    problems.push(`coverage: only ${taught} of ${core.length} core topics are taught`);
  }
  return problems;
}
