import type { Fact, SlotStyle, Unit } from "./types.ts";

/** How a unit is written in crisp text, with its leading separator. */
export const UNIT_SYMBOL: Record<Unit, string> = {
  "%": "%",
  ":1": ":1",
  x: "x",
  mm: " mm",
  m: " m",
  "m/s": " m/s",
  "°C": " °C",
  s: " s",
  ms: " ms",
  Hz: " Hz",
  kHz: " kHz",
  frames: " frames",
  "frames/s": " frames/s",
  calls: " calls",
  tokens: " tokens",
  bytes: " bytes",
  bits: " bits",
  samples: " samples",
  count: "",
};

/**
 * How a unit is spoken when the value is exactly one, with its leading
 * separator. A unit with no entry here falls back to its plural form;
 * hertz and kilohertz are already invariant.
 */
const UNIT_WORD_ONE: Partial<Record<Unit, string>> = {
  mm: " millimeter",
  m: " meter",
  "m/s": " meter per second",
  "°C": " degree Celsius",
  s: " second",
  ms: " millisecond",
  Hz: " hertz",
  kHz: " kilohertz",
  frames: " frame",
  "frames/s": " frame per second",
  calls: " call",
  tokens: " token",
  bytes: " byte",
  bits: " bit",
  samples: " sample",
};

/** How a unit is spoken, with its leading separator. */
export const UNIT_WORD: Record<Unit, string> = {
  "%": " percent",
  ":1": " to one",
  x: " times",
  mm: " millimeters",
  m: " meters",
  "m/s": " meters per second",
  "°C": " degrees Celsius",
  s: " seconds",
  ms: " milliseconds",
  Hz: " hertz",
  kHz: " kilohertz",
  frames: " frames",
  "frames/s": " frames per second",
  calls: " calls",
  tokens: " tokens",
  bytes: " bytes",
  bits: " bits",
  samples: " samples",
  count: "",
};

export function isUnit(value: unknown): value is Unit {
  return typeof value === "string" && Object.hasOwn(UNIT_SYMBOL, value);
}

/**
 * Every written form the audit's two number scanners read for a unit: the
 * symbols and words this module prints, both the one and the many, plus the
 * British spellings a page may write. The scanners are built from this list
 * rather than their own copies, so a spoken form this module emits ("meters
 * per second", "degrees Celsius") is always one they read back.
 */
export const UNIT_FORMS: readonly { form: string; unit: Unit }[] = (() => {
  const forms: { form: string; unit: Unit }[] = [];
  const add = (raw: string, unit: Unit): void => {
    const form = raw.trim();
    if (form.length > 0 && !forms.some((entry) => entry.form === form)) forms.push({ form, unit });
  };
  for (const unit of Object.keys(UNIT_SYMBOL) as Unit[]) add(UNIT_SYMBOL[unit], unit);
  for (const unit of Object.keys(UNIT_WORD) as Unit[]) add(UNIT_WORD[unit], unit);
  for (const [unit, word] of Object.entries(UNIT_WORD_ONE) as [Unit, string][]) add(word, unit);
  add("millimetre", "mm");
  add("millimetres", "mm");
  add("metre", "m");
  add("metres", "m");
  return forms;
})();

/**
 * Half away from zero: the schoolbook "half up" a printed number uses.
 * 2.5 at zero decimals is 3, and -2.5 is -3.
 */
export function roundHalfUp(value: number, precision: number): number {
  if (!Number.isInteger(precision) || precision < 0 || precision > 12) {
    throw new Error(`precision must be an integer between 0 and 12, got ${precision}`);
  }
  const factor = 10 ** precision;
  const scaled = value * factor;
  const rounded = Math.round(Math.abs(scaled) + 1e-9) * (scaled < 0 ? -1 : 1);
  return rounded / factor;
}

/** A number written at a fixed precision, or naturally when precision is absent. */
export function formatNumber(value: number, precision?: number): string {
  if (!Number.isFinite(value)) throw new Error(`cannot print the non-finite number ${value}`);
  if (precision === undefined) return Object.is(value, -0) ? "0" : String(value);
  return roundHalfUp(value, precision).toFixed(precision);
}

const ONES = [
  "zero", "one", "two", "three", "four", "five", "six", "seven", "eight", "nine",
  "ten", "eleven", "twelve", "thirteen", "fourteen", "fifteen", "sixteen",
  "seventeen", "eighteen", "nineteen",
];
const TENS = ["", "", "twenty", "thirty", "forty", "fifty", "sixty", "seventy", "eighty", "ninety"];

function belowHundred(n: number): string {
  if (n < 20) return ONES[n] ?? String(n);
  const tens = TENS[Math.floor(n / 10)] ?? "";
  const ones = n % 10;
  return ones === 0 ? tens : `${tens}-${ONES[ones] ?? String(ones)}`;
}

function belowThousand(n: number): string {
  const hundreds = Math.floor(n / 100);
  const rest = n % 100;
  const head = hundreds === 0 ? "" : `${ONES[hundreds] ?? String(hundreds)} hundred`;
  if (rest === 0) return head;
  return head === "" ? belowHundred(rest) : `${head} ${belowHundred(rest)}`;
}

/** An integer 0..999999 in words, or null when it is not one. */
export function numberWords(value: number): string | null {
  if (!Number.isInteger(value) || value < 0 || value > 999_999) return null;
  if (value === 0) return "zero";
  const thousands = Math.floor(value / 1000);
  const rest = value % 1000;
  const head = thousands === 0 ? "" : `${belowThousand(thousands)} thousand`;
  if (rest === 0) return head;
  return head === "" ? belowThousand(rest) : `${head} ${belowThousand(rest)}`;
}

/** A fact written in one of the slot styles. */
export function formatFact(fact: Fact, style: SlotStyle = "unit"): string {
  const number = formatNumber(fact.value, fact.precision);
  switch (style) {
    case "bare":
      return number;
    case "words": {
      const word = UNIT_WORD[fact.unit];
      const spoken = numberWords(fact.value);
      if (spoken !== null && word !== undefined) {
        const unitWord = fact.value === 1 ? (UNIT_WORD_ONE[fact.unit] ?? word) : word;
        return spoken + unitWord;
      }
      return number + UNIT_SYMBOL[fact.unit];
    }
    case "about":
      return `about ${number}${UNIT_SYMBOL[fact.unit]}`;
    case "atleast":
      return `at least ${number}${UNIT_SYMBOL[fact.unit]}`;
    case "atmost":
      return `at most ${number}${UNIT_SYMBOL[fact.unit]}`;
    case "unit":
      return number + UNIT_SYMBOL[fact.unit];
  }
}
