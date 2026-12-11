import type { ExplanationSpec, Rendered, ResolvedStep, Story, Unit } from "../kit/model/types.ts";
import { describeFacts, matchesFact, type Hedge, type Printed } from "../kit/model/facts.ts";
import { formatFact, UNIT_FORMS } from "../kit/model/units.ts";

export interface PrintedNumber extends Printed {
  /** The digits or word phrase as written. */
  raw: string;
  /** Character offset in the scanned text. */
  at: number;
}

const ONES: Record<string, number> = {
  zero: 0, one: 1, two: 2, three: 3, four: 4, five: 5, six: 6, seven: 7,
  eight: 8, nine: 9, ten: 10, eleven: 11, twelve: 12, thirteen: 13,
  fourteen: 14, fifteen: 15, sixteen: 16, seventeen: 17, eighteen: 18,
  nineteen: 19,
};
const TENS: Record<string, number> = {
  twenty: 20, thirty: 30, forty: 40, fifty: 50, sixty: 60, seventy: 70,
  eighty: 80, ninety: 90,
};
const SCALE: Record<string, number> = { hundred: 100, thousand: 1000, million: 1e6, billion: 1e9 };
const NUMWORD = [...Object.keys(ONES), ...Object.keys(TENS), ...Object.keys(SCALE)]
  .sort((a, b) => b.length - a.length)
  .join("|");
const WORD = new RegExp(`\\b(?:${NUMWORD})\\b(?:(?:[-\\s]+(?:and[-\\s]+)?)(?:${NUMWORD})\\b)*`, "gi");

const APPROX = /(?:\b(?:about|around|roughly|nearly|almost|approximately|some)\s*$|~\s*$)/i;
const NO_MORE_THAN = /\b(?:no|not)\s+more\s+than\s*$/i;
const NO_LESS_THAN = /\b(?:no|not)\s+less\s+than\s*$/i;
const ATLEAST = /\b(more than|over|above|at least|upwards of)\s*$/i;
const ATMOST = /\b(less than|under|below|at most|up to|within)\s*$/i;

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

// Longest first, so "meters per second" wins over "meters" and "mm" over
// "m"; the terminator keeps a form from matching the start of a longer word.
const AFTER_FORMS = UNIT_FORMS.map((entry) => escapeRegExp(entry.form)).sort(
  (a, b) => b.length - a.length,
);
const UNIT_AFTER = new RegExp(`^(?:\\s*(${AFTER_FORMS.join("|")})(?![\\p{L}\\d]))`, "iu");
const UNIT_NAME = new Map(UNIT_FORMS.map((entry) => [entry.form.toLowerCase(), entry.unit]));

function wordsValue(phrase: string): number | null {
  let total = 0;
  let current = 0;
  let any = false;
  for (const word of phrase.toLowerCase().split(/[-\s]+/).filter((part) => part && part !== "and")) {
    if (word in ONES) {
      current += ONES[word] ?? 0;
      any = true;
    } else if (word in TENS) {
      current += TENS[word] ?? 0;
      any = true;
    } else if (word === "hundred") {
      current = (current || 1) * 100;
      any = true;
    } else if (word in SCALE) {
      total += (current || 1) * (SCALE[word] ?? 1);
      current = 0;
      any = true;
    }
  }
  return any ? total + current : null;
}

function unitAfter(
  text: string,
  index: number,
): { unit: Unit | null; end: number; ratioInWords: boolean } {
  const match = UNIT_AFTER.exec(text.slice(index));
  if (match === null) return { unit: null, end: index, ratioInWords: false };
  // The whole match, leading space and a multi-word form included, is how far
  // the unit reaches; the text after it starts at `end`.
  const written = (match[1] ?? "").trim();
  const unit = UNIT_NAME.get(written.toLowerCase());
  if (unit === undefined) return { unit: null, end: index, ratioInWords: false };
  return {
    unit,
    end: index + match[0].length,
    ratioInWords: written.toLowerCase() === "to one",
  };
}

function hedgeBefore(plain: string, index: number): Hedge {
  const before = plain.slice(Math.max(0, index - 24), index);
  // a negated comparison reads as the opposite direction, so it is tested first
  if (NO_MORE_THAN.test(before)) return "atmost";
  if (NO_LESS_THAN.test(before)) return "atleast";
  if (APPROX.test(before)) return "approx";
  if (ATLEAST.test(before)) return "atleast";
  if (ATMOST.test(before)) return "atmost";
  return null;
}

/**
 * Every number a reader sees in `text`: digits with thousands separators and
 * decimals, number words of three or more, each with the unit written after
 * it and the hedge written before it. A digit glued to letters is a name,
 * not a quantity, and the `1` of a `3:1` ratio belongs to the ratio.
 */
export function numbersIn(text: string): PrintedNumber[] {
  const plain = String(text).replace(/<[^>]+>/g, " ");
  const out: PrintedNumber[] = [];

  const digits = /(?<![\p{L}_\d.,])[-−]?(\d{1,3}(?:,\d{3})+|\d+)(?:\.(\d+))?(?![\p{L}_]*\d)/gu;
  let match: RegExpExecArray | null = digits.exec(plain);
  while (match !== null) {
    const raw = match[0];
    const at = match.index;
    // A dotted version ("2.1.280", "1.2.3.4") is a name, not a quantity:
    // three or more numeric components are skipped whole, as 3D is.
    const dots = raw.split(".").length - 1;
    const continuesDotted =
      plain.charAt(at + raw.length) === "." && /\d/u.test(plain.charAt(at + raw.length + 1));
    if (dots + (continuesDotted ? 1 : 0) >= 2) {
      const dotted = /^[-−]?\d[\d,]*(?:\.\d+)+/u.exec(plain.slice(at));
      if (dotted !== null) digits.lastIndex = Math.max(digits.lastIndex, at + dotted[0].length);
      match = digits.exec(plain);
      continue;
    }
    const value = Number(raw.replace(/,/g, "").replace("−", "-"));
    const parsed = unitAfter(plain, at + raw.length);
    // a digit glued to letters that name no unit is a label ("3D"), not a quantity
    const gluedToLabel = parsed.unit === null && /\p{L}/u.test(plain.charAt(at + raw.length));
    if (Number.isFinite(value) && !gluedToLabel) {
      const decimals = match[2]?.length ?? 0;
      out.push({
        raw,
        value,
        step: 10 ** -decimals,
        unit: parsed.unit,
        hedge: hedgeBefore(plain, at),
        at,
      });
      if (parsed.end > digits.lastIndex) digits.lastIndex = parsed.end;
    }
    match = digits.exec(plain);
  }

  for (const wordMatch of plain.matchAll(WORD)) {
    const whole = wordMatch[0];
    // "and" joins a spelled number only when a scale word is present ("one hundred
    // and five"); "three and four" is two quantities
    const spelled =
      /\s+and\s+/i.test(whole) && !/\b(?:hundred|thousand|million|billion)\b/i.test(whole)
        ? whole.split(/\s+and\s+/i)
        : [whole];
    let searched = 0;
    for (const part of spelled) {
      const partAt = whole.indexOf(part, searched);
      if (partAt < 0) continue;
      searched = partAt + part.length;
      const phrase = part.trim().replace(/[-\s]+(?:and)?$/i, "");
      const base = wordsValue(phrase);
      if (base === null || base < 3) continue;
      const at = wordMatch.index + partAt;
      const afterIndex = at + part.trim().length;
      const after = plain.slice(afterIndex, afterIndex + 14);
      let value = base;
      // a spelled number is exact as written; only a scale word can make it approximate
      let step = 1;
      if (/^\s*tenths?\b/i.test(after)) {
        value /= 10;
        step = 0.1;
      } else if (/^\s*hundredths?\b/i.test(after)) {
        value /= 100;
        step = 0.01;
      }
      const parsed = unitAfter(plain, afterIndex);
      const printed: PrintedNumber = {
        raw: phrase,
        value,
        step,
        unit: parsed.unit,
        hedge: hedgeBefore(plain, at),
        at,
      };
      // A spelled number followed by "to one" may state a ratio or end a
      // range, so the number keeps that ambiguity for the match to resolve.
      // Beside a digit the same words read as a ratio and nothing is kept.
      if (parsed.ratioInWords) printed.ratioInWords = true;
      out.push(printed);
    }
  }

  return out.sort((a, b) => a.at - b.at);
}

/**
 * Whether a printed number is covered by a declared illustrative phrase in
 * the text that carries it. The phrase must appear in the text, and its own
 * quantity must be the printed one: the phrase is parsed for whole numbers,
 * boundaries included, and one must carry the same value and the same unit.
 * A substring match is not enough - "about 120 ms" does not excuse 20 ms, and
 * "1000 tokens" does not excuse 0, 10 or 100.
 */
export function isIllustrative(printed: PrintedNumber, illustrative: string[], text: string): boolean {
  const lower = text.toLowerCase();
  return illustrative.some((phrase) => {
    if (!lower.includes(phrase.toLowerCase())) return false;
    return numbersIn(phrase).some(
      (quantity) => quantity.value === printed.value && quantity.unit === printed.unit,
    );
  });
}

/** A printed number as a failure message writes it: the digits and their unit. */
export function printedForm(printed: PrintedNumber): string {
  if (printed.unit === null) return printed.raw;
  if (printed.unit === "%" || printed.unit === ":1" || printed.unit === "x") {
    return `${printed.raw}${printed.unit}`;
  }
  return `${printed.raw} ${printed.unit}`;
}

/** Every text of a resolved step that a reader sees, in a stable order. */
export function textsOfStep(step: ResolvedStep): { where: string; text: string }[] {
  const prefix = `step:${step.step}:${step.variant}`;
  const out = [
    { where: `${prefix}:title`, text: step.texts.title },
    { where: `${prefix}:narration`, text: step.texts.narration },
  ];
  for (const callout of step.texts.callouts) {
    out.push({ where: `${prefix}:callout:${callout.target}`, text: callout.label });
  }
  for (const telemetry of step.texts.telemetry) {
    out.push({ where: `${prefix}:telemetry:${telemetry.id}`, text: `${telemetry.label} ${telemetry.text}` });
  }
  if (step.texts.challenge !== null) {
    out.push({ where: `${prefix}:challenge`, text: step.texts.challenge });
  }
  return out;
}

export function sourceFacts(story: Story): { id: string; label: string; fact: { value: number; unit: Unit } }[] {
  const out: { id: string; label: string; fact: { value: number; unit: Unit } }[] = [];
  for (const source of story.sources) {
    if (source.value === undefined) continue;
    out.push({ id: source.id, label: source.label, fact: source.value });
  }
  return out;
}

function describeAllow(allow: Story["allow"]): string {
  if (allow.length === 0) return "none";
  return allow.map((entry) => `${formatFact(entry)} (${entry.why})`).join(", ");
}

function describeSources(sources: { label: string; fact: { value: number; unit: Unit } }[]): string {
  if (sources.length === 0) return "none";
  return sources.map((source) => `${formatFact(source.fact)} (${source.label})`).join(", ");
}

/**
 * Every number in every text a reader sees must be a fact of that step and
 * variant at the printed precision, an allow value, or a source value.
 * A failure names the number, the facts considered, the allow list and the
 * source values, so the author can see which of the three is missing.
 */
export function checkNumbers(explanation: ExplanationSpec, rendered: Rendered): string[] {
  const problems: string[] = [];
  const allow = explanation.story.allow;
  const sources = sourceFacts(explanation.story);
  const seen = new Set<string>();
  for (const step of rendered.steps) {
    const facts = Object.values(step.sim);
    for (const { where, text } of textsOfStep(step)) {
      for (const printed of numbersIn(text)) {
        if (facts.some((value) => matchesFact(printed, value))) continue;
        if (allow.some((entry) => matchesFact(printed, entry))) continue;
        if (sources.some((source) => matchesFact(printed, source.fact))) continue;
        if (isIllustrative(printed, explanation.story.illustrative, text)) continue;
        const key = `${where}:${printed.raw}:${printed.at}`;
        if (seen.has(key)) continue;
        seen.add(key);
        const around = text.slice(Math.max(0, printed.at - 30), printed.at + 30).replace(/\s+/g, " ");
        problems.push(
          `numbers: "${printedForm(printed)}" in step ${step.step} variant ${step.variant} ("...${around}...") matches no fact; ` +
            `facts: ${describeFacts(step.sim)}; allow: ${describeAllow(allow)}; sources: ${describeSources(sources)}`,
        );
      }
    }
  }
  return problems;
}
