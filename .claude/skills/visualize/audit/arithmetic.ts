/**
 * Every piece of arithmetic a page prints, done again from the printed
 * numbers: "29 + 12 - 5 - 10 = 26 mm", "2.67 × 1.4 = 3.74", "3.74 ÷ 1.4 =
 * 2.67". Shares rounded one by one can stop adding up to the printed whole,
 * and no other check sees it because every printed number came from the
 * model.
 *
 * A sum or a difference must add up exactly as printed, because a reader
 * adds the digits, and its operands must convert to one unit: millimetres add
 * to metres, seconds do not add to millimetres. In a product or quotient each
 * printed number stands for any value that rounds to it, so the equation
 * holds when some values within half a unit of each printed digit satisfy it:
 * interval arithmetic over the left side must meet the right side's interval.
 * A product's typed operands are moved to the base of their dimensions, the
 * dimensions are added or subtracted, and a result unit carrying a different
 * dimension is refused; an additive part of a product expression that mixes
 * units is refused too. With no typed operand the printed digits are compared
 * as written. This reads the words only; it does not use the page's model.
 */

import { UNIT_FORMS } from "../kit/model/units.ts";

export interface ArithmeticText {
  where: string;
  text: string;
}

export interface ArithmeticResult {
  checked: number;
  problems: string[];
}

const NUM = String.raw`(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?`;
const SIGNED_NUM = String.raw`[-−]?${NUM}`;

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * The written forms only the equation scanner reads: torque and
 * rotational-speed units and the plain dimensions the story's Unit union
 * does not carry, plus the British length spellings. Everything else comes
 * from UNIT_FORMS, so a unit's spoken form cannot drift from what
 * numbers.ts reads.
 */
const EXTRA_UNITS: Record<string, string> = {
  "N·mm": "N·mm",
  "N·m": "N·m",
  vph: "vph",
  rpm: "rpm",
  cm: "cm",
  km: "km",
  kg: "kg",
  g: "g",
  "°": "°",
  N: "N",
  V: "V",
  A: "A",
  W: "W",
  teeth: "teeth",
  links: "links",
  count: "count",
  // A power is its own unit, not the base: `6 m²` is an area, and reading
  // it as `m` would refuse every correct area equation.
  "m²": "m²",
  "cm²": "cm²",
  "mm²": "mm²",
  "km²": "km²",
  "m³": "m³",
  "cm³": "cm³",
  "mm³": "mm³",
  "km³": "km³",
  "m^2": "m²",
  "cm^2": "cm²",
  "mm^2": "mm²",
  "km^2": "km²",
  "m^3": "m³",
  "cm^3": "cm³",
  "mm^3": "mm³",
  "km^3": "km³",
};

/**
 * Every unit written after a number, longest first, so `samples` never reads
 * as `s` and `frames/s` never as `frames`; the terminator after each form
 * keeps a unit from matching the start of a longer word, so `millimetres`
 * never reads as `m`. `x` is left out: with a leading space it is the
 * multiplication operator, and only a glued `3x` is a unit. `:1` and `%`
 * stay glued to their digits.
 */
const WORD_UNITS = [
  ...new Set([...UNIT_FORMS.map((entry) => entry.form), ...Object.keys(EXTRA_UNITS)]),
]
  .filter((form) => form !== "x")
  .sort((a, b) => b.length - a.length)
  .map(escapeRegExp);
const UNIT_BODY = String.raw`(?:(?:\s?(?:${WORD_UNITS.join("|")})|x|:1|%)(?![\p{L}\d]))?`;
/** A sign belongs to the number: `-2 x 3` is one negative operand. */
const OPERAND = `${SIGNED_NUM}${UNIT_BODY}`;
const OP = String.raw`[+−×÷]|-(?=\s)|x|\/`;
const MOD = /(?<![\d,.])(\d{1,3}(?:,\d{3})+|\d+) mod (\d+) = (\d+)\b/g;
// The lookbehind keeps a match from starting inside a dotted version, which
// is a name: `2.1.280 + 1` is not `1.280 + 1`.
const EQ = new RegExp(
  `(?<![\\d.,])(${OPERAND}(?:\\s*(?:${OP})\\s*${OPERAND})+)\\s*=\\s*(${SIGNED_NUM})(${UNIT_BODY})`,
  "gu",
);

const AT_NUMBER = new RegExp(`^(${SIGNED_NUM})(${UNIT_BODY})`, "u");
const AT_OP = /^[+−×÷]|^-|^x|^\//;
const AT_SPACE = /^\s/;

type Interval = [number, number];

/** Length, mass and time exponents; a count-like unit carries none of them. */
type Dim = [number, number, number];

const DIMENSIONLESS: Dim = [0, 0, 0];

/** One printed operand: its value, its canonical unit and the bare digits. */
interface Operand {
  value: number;
  /** The unit as a canonical symbol, or null when none is written. */
  unit: string | null;
  /** The unit as the page wrote it, for failure messages. */
  written: string | null;
  text: string;
}

type Token = Operand | { op: string };

/** The symbol a written unit form counts as, from the one shared form list. */
const UNIT_BY_FORM = new Map(UNIT_FORMS.map((entry) => [entry.form, entry.unit as string]));

function canonicalUnit(written: string): string {
  return UNIT_BY_FORM.get(written) ?? EXTRA_UNITS[written] ?? written;
}

function num(text: string): number {
  return Number(text.replace(/,/g, "").replace("−", "-"));
}

function decimals(text: string): number {
  return (text.split(".")[1] ?? "").length;
}

/** Float-noise tolerance at the operands' own scale, far below one printed unit. */
function toleranceFor(...values: number[]): number {
  const scale = Math.max(1, ...values.map((value) => Math.abs(value)));
  return 32 * Number.EPSILON * scale;
}

interface UnitScale {
  family: string;
  toBase: number;
}

/** The units a sum may convert between; anything else converts only to itself. */
const UNIT_SCALES: Record<string, UnitScale> = {
  mm: { family: "length", toBase: 0.001 },
  cm: { family: "length", toBase: 0.01 },
  m: { family: "length", toBase: 1 },
  km: { family: "length", toBase: 1000 },
  g: { family: "mass", toBase: 0.001 },
  kg: { family: "mass", toBase: 1 },
  ms: { family: "time", toBase: 0.001 },
  s: { family: "time", toBase: 1 },
  Hz: { family: "frequency", toBase: 1 },
  kHz: { family: "frequency", toBase: 1000 },
  "m/s": { family: "speed", toBase: 1 },
  N: { family: "force", toBase: 1 },
  "N·m": { family: "torque", toBase: 1 },
  "N·mm": { family: "torque", toBase: 0.001 },
  // Area and volume are families of their own: their scales are the base
  // unit raised to the power, and a length family would let `1 m² + 1 m`
  // convert and add.
  "m²": { family: "area", toBase: 1 },
  "cm²": { family: "area", toBase: 0.0001 },
  "mm²": { family: "area", toBase: 0.000001 },
  "km²": { family: "area", toBase: 1000000 },
  "m³": { family: "volume", toBase: 1 },
  "cm³": { family: "volume", toBase: 0.000001 },
  "mm³": { family: "volume", toBase: 1e-9 },
  "km³": { family: "volume", toBase: 1e9 },
};

/**
 * One value moved into a target unit, or null when the two units do not mix.
 * A bare number in a sum reads in the target unit. A unit with no scale entry
 * (frames, calls, °C, ...) converts only to itself.
 */
function convert(value: number, from: string | null, to: string | null): number | null {
  if (from === to) return value;
  if (from === null || to === null) return value;
  const a = UNIT_SCALES[from];
  const b = UNIT_SCALES[to];
  if (a === undefined || b === undefined || a.family !== b.family) return null;
  return (value * a.toBase) / b.toBase;
}

/** What each unit contributes when units are multiplied, and its base scale. */
interface Shape {
  dim: Dim;
  base: number;
}

const UNIT_SHAPES: Record<string, Shape> = {
  mm: { dim: [1, 0, 0], base: 0.001 },
  cm: { dim: [1, 0, 0], base: 0.01 },
  m: { dim: [1, 0, 0], base: 1 },
  km: { dim: [1, 0, 0], base: 1000 },
  g: { dim: [0, 1, 0], base: 0.001 },
  kg: { dim: [0, 1, 0], base: 1 },
  ms: { dim: [0, 0, 1], base: 0.001 },
  s: { dim: [0, 0, 1], base: 1 },
  Hz: { dim: [0, 0, -1], base: 1 },
  kHz: { dim: [0, 0, -1], base: 1000 },
  "m/s": { dim: [1, 0, -1], base: 1 },
  "frames/s": { dim: [0, 0, -1], base: 1 },
  vph: { dim: [0, 0, -1], base: 1 },
  rpm: { dim: [0, 0, -1], base: 1 },
  N: { dim: [1, 1, -2], base: 1 },
  "N·m": { dim: [2, 1, -2], base: 1 },
  "N·mm": { dim: [2, 1, -2], base: 0.001 },
  "m²": { dim: [2, 0, 0], base: 1 },
  "cm²": { dim: [2, 0, 0], base: 0.0001 },
  "mm²": { dim: [2, 0, 0], base: 0.000001 },
  "km²": { dim: [2, 0, 0], base: 1000000 },
  "m³": { dim: [3, 0, 0], base: 1 },
  "cm³": { dim: [3, 0, 0], base: 0.000001 },
  "mm³": { dim: [3, 0, 0], base: 1e-9 },
  "km³": { dim: [3, 0, 0], base: 1e9 },
};

const NO_SHAPE: Shape = { dim: DIMENSIONLESS, base: 1 };

function shapeOf(unit: string): Shape {
  return UNIT_SHAPES[unit] ?? NO_SHAPE;
}

function combineDims(a: Dim, b: Dim, sign: 1 | -1): Dim {
  return [a[0] + sign * b[0], a[1] + sign * b[1], a[2] + sign * b[2]];
}

function sameDim(a: Dim, b: Dim): boolean {
  return a[0] === b[0] && a[1] === b[1] && a[2] === b[2];
}

/** Split a left side into operands and operators, or null when it is not one. */
function tokenize(left: string): Token[] | null {
  const tokens: Token[] = [];
  let i = 0;
  while (i < left.length) {
    while (i < left.length && AT_SPACE.test(left.charAt(i))) i += 1;
    if (i >= left.length) break;
    const number = AT_NUMBER.exec(left.slice(i));
    if (number === null) return null;
    const text = number[1] ?? "";
    const written = (number[2] ?? "").trim();
    tokens.push({
      value: num(text),
      unit: written.length === 0 ? null : canonicalUnit(written),
      written: written.length === 0 ? null : written,
      text,
    });
    i += number[0].length;
    while (i < left.length && AT_SPACE.test(left.charAt(i))) i += 1;
    if (i >= left.length) break;
    const op = AT_OP.exec(left.slice(i));
    if (op === null) return null;
    const sign = op[0];
    tokens.push({ op: sign === "-" ? "−" : sign === "x" ? "×" : sign === "/" ? "÷" : sign });
    i += sign.length;
  }
  return tokens;
}

/** One term of a product: an interval, the dimension it carries and its unit. */
interface Measure {
  lo: number;
  hi: number;
  /** The dimension, or null when the term is a bare number. */
  dim: Dim | null;
  /** The factor from the term's written unit to the numbers above. */
  base: number;
  /** The canonical unit when the term is one operand, else null. */
  unit: string | null;
  /** How the term is written, for a failure message. */
  label: string | null;
}

function measureOf(operand: Operand, scale: boolean): Measure {
  const half = 0.5 * 10 ** -decimals(operand.text);
  const unit = operand.unit;
  if (unit === null) {
    return {
      lo: operand.value - half,
      hi: operand.value + half,
      dim: null,
      base: 1,
      unit: null,
      label: null,
    };
  }
  const shape = shapeOf(unit);
  const base = scale ? shape.base : 1;
  return {
    lo: (operand.value - half) * base,
    hi: (operand.value + half) * base,
    dim: shape.dim,
    base,
    unit,
    label: operand.written,
  };
}

function multiplyMeasure(a: Measure, b: Measure): Measure {
  const products = [a.lo * b.lo, a.lo * b.hi, a.hi * b.lo, a.hi * b.hi];
  let dim: Dim | null;
  let label: string | null;
  if (a.dim === null) {
    dim = b.dim;
    label = b.label;
  } else if (b.dim === null) {
    dim = a.dim;
    label = a.label;
  } else {
    dim = combineDims(a.dim, b.dim, 1);
    label = `${a.label ?? "one unit"} × ${b.label ?? "another unit"}`;
  }
  return {
    lo: Math.min(...products),
    hi: Math.max(...products),
    dim,
    base: a.base * b.base,
    unit: null,
    label,
  };
}

function divideMeasure(a: Measure, b: Measure, problems: string[]): Measure {
  if (b.lo <= 0 && b.hi >= 0) {
    problems.push("the divisor can be zero, so the quotient has no finite range");
    return { lo: -Infinity, hi: Infinity, dim: a.dim, base: a.base, unit: null, label: null };
  }
  const quotients = [a.lo / b.lo, a.lo / b.hi, a.hi / b.lo, a.hi / b.hi];
  let dim: Dim | null;
  let label: string | null;
  if (a.dim === null && b.dim === null) {
    dim = null;
    label = null;
  } else if (b.dim === null) {
    dim = a.dim;
    label = a.label;
  } else if (a.dim === null) {
    dim = combineDims(DIMENSIONLESS, b.dim, -1);
    label = `1 ÷ ${b.label ?? "one unit"}`;
  } else {
    dim = combineDims(a.dim, b.dim, -1);
    label = `${a.label ?? "one unit"} ÷ ${b.label ?? "another unit"}`;
  }
  return {
    lo: Math.min(...quotients),
    hi: Math.max(...quotients),
    dim,
    base: a.base / b.base,
    unit: null,
    label,
  };
}

/** Why two additive terms cannot share a sum, or null when they can. */
function sumProblem(a: Measure, b: Measure): string | null {
  if (a.dim === null || b.dim === null) return null;
  if (a.unit !== null && b.unit !== null && convert(1, a.unit, b.unit) === null) {
    return `the sum mixes ${a.label ?? a.unit} and ${b.label ?? b.unit}; convert the operands to one unit`;
  }
  if (!sameDim(a.dim, b.dim)) {
    return `the sum mixes ${a.label ?? "one unit"} and ${b.label ?? "another unit"}; convert the operands to one unit`;
  }
  return null;
}

/** A bare term reads in the unit of the typed terms it is added to. */
function adopt(term: Measure, reference: Measure): Measure {
  if (term.dim !== null || reference.dim === null) return term;
  return {
    lo: term.lo * reference.base,
    hi: term.hi * reference.base,
    dim: reference.dim,
    base: reference.base,
    unit: reference.unit,
    label: reference.label,
  };
}

interface Evaluation {
  interval: Interval;
  exact: boolean;
  problems: string[];
  /** The factor from the printed result to the numbers the left side is in. */
  rightScale: number;
}

/** A sum or difference: exact digits, every operand in one unit. */
function evaluateExact(tokens: Token[], first: Operand, rightUnit: string | null): Evaluation {
  const target = rightUnit ?? first.unit ?? null;
  const problems: string[] = [];
  for (const token of tokens) {
    if (!("value" in token) || token.unit === null || target === null) continue;
    if (convert(token.value, token.unit, target) === null) {
      problems.push(
        `the sum mixes ${token.written ?? token.unit} and ${target}; convert the operands to one unit`,
      );
      break;
    }
  }
  const valueOf = (operand: Operand): number => {
    const value = convert(operand.value, operand.unit, target);
    return value === null ? NaN : value;
  };
  let total = valueOf(first);
  for (let i = 1; i < tokens.length; i += 2) {
    const opToken = tokens[i];
    const numberToken = tokens[i + 1];
    if (
      opToken === undefined || numberToken === undefined ||
      !("op" in opToken) || !("value" in numberToken)
    ) {
      return { interval: [NaN, NaN], exact: true, problems, rightScale: 1 };
    }
    const next = valueOf(numberToken);
    total = opToken.op === "−" ? total - next : total + next;
  }
  return { interval: [total, total], exact: true, problems, rightScale: 1 };
}

/** A product or quotient: intervals in base units, dimensions combined. */
function evaluateProduct(tokens: Token[], first: Operand, rightUnit: string | null): Evaluation {
  const problems: string[] = [];
  const typed = tokens.filter((token): token is Operand => "value" in token && token.unit !== null);
  const scale = rightUnit !== null && typed.length > 0;
  const rightScale = scale && rightUnit !== null ? shapeOf(rightUnit).base : 1;
  if (rightUnit !== null && typed.length === 1) {
    const only = typed[0];
    if (only !== undefined && only.unit !== null && convert(1, only.unit, rightUnit) === null) {
      problems.push(
        `the product mixes ${only.written ?? only.unit} and ${rightUnit}; convert the operands to one unit`,
      );
    }
  }

  const terms: { sign: string; measure: Measure }[] = [];
  let current = measureOf(first, scale);
  let sign = "+";
  for (let i = 1; i < tokens.length; i += 2) {
    const opToken = tokens[i];
    const numberToken = tokens[i + 1];
    if (
      opToken === undefined || numberToken === undefined ||
      !("op" in opToken) || !("value" in numberToken)
    ) {
      return { interval: [NaN, NaN], exact: false, problems, rightScale };
    }
    const next = measureOf(numberToken, scale);
    if (opToken.op === "×" || opToken.op === "÷") {
      current = opToken.op === "×" ? multiplyMeasure(current, next) : divideMeasure(current, next, problems);
    } else {
      terms.push({ sign, measure: current });
      sign = opToken.op;
      current = next;
    }
  }
  terms.push({ sign, measure: current });

  // The sum-unit check reaches into a product expression: every additive part
  // of one must carry a single dimension.
  const reference = terms.find((term) => term.measure.dim !== null)?.measure ?? null;
  if (reference !== null) {
    for (const term of terms) {
      const problem = sumProblem(reference, term.measure);
      if (problem !== null) {
        problems.push(problem);
        break;
      }
    }
    if (problems.length === 0 && rightUnit !== null && reference.dim !== null) {
      if (!sameDim(reference.dim, shapeOf(rightUnit).dim)) {
        problems.push(
          `the product's units do not combine to ${rightUnit}; convert the operands to one unit`,
        );
      }
    }
  }

  const summed = terms.map((term) => ({
    sign: term.sign,
    measure: reference === null ? term.measure : adopt(term.measure, reference),
  }));
  const head = summed[0];
  if (head === undefined) return { interval: [NaN, NaN], exact: false, problems, rightScale };
  let total: Interval = [head.measure.lo, head.measure.hi];
  for (const term of summed.slice(1)) {
    const interval: Interval = [term.measure.lo, term.measure.hi];
    total = term.sign === "−"
      ? [total[0] - interval[1], total[1] - interval[0]]
      : [total[0] + interval[0], total[1] + interval[1]];
  }
  return { interval: total, exact: false, problems, rightScale };
}

function evaluate(left: string, rightUnit: string | null): Evaluation {
  const tokens = tokenize(left);
  const first = tokens?.[0];
  if (tokens === null || first === undefined || !("value" in first)) {
    return { interval: [NaN, NaN], exact: false, problems: [], rightScale: 1 };
  }
  const exact = !tokens.some((token) => "op" in token && (token.op === "×" || token.op === "÷"));
  return exact ? evaluateExact(tokens, first, rightUnit) : evaluateProduct(tokens, first, rightUnit);
}

/** Check every equation in the texts. Returns how many were checked, and one line per problem. */
export function checkArithmetic(texts: ArithmeticText[]): ArithmeticResult {
  let checked = 0;
  const problems: string[] = [];
  for (const { where, text } of texts) {
    // "half of 17 teeth × 12.7 mm" is an exact half: written as a product with a precise 0.5
    const line = String(text)
      .replace(/\s+/g, " ")
      .replace(/\b(?:half of|½ of|½ ×) (?=\d)/g, "0.500000 × ");
    for (const match of line.matchAll(EQ)) {
      const left = match[1];
      const rightText = match[2];
      if (left === undefined || rightText === undefined) continue;
      const rightUnitWritten = match[3] ?? "";
      const rightUnitText = rightUnitWritten.trim();
      const rightUnit = rightUnitText.length === 0 ? null : canonicalUnit(rightUnitText);
      const evaluation = evaluate(left, rightUnit);
      checked++;
      if (evaluation.problems.length > 0) {
        for (const problem of evaluation.problems) {
          problems.push(`${where}: "${match[0]}" - ${problem}`);
        }
        continue;
      }
      const right = num(rightText) * evaluation.rightScale;
      const [lo, hi] = evaluation.interval;
      let holds: boolean;
      if (evaluation.exact) {
        const tolerance = toleranceFor(lo, hi, right);
        holds = Math.abs(hi - right) <= tolerance;
      } else {
        const half = 0.5 * 10 ** -decimals(rightText) * evaluation.rightScale;
        const tolerance = toleranceFor(lo, hi, right, half);
        holds = hi >= right - half - tolerance && lo < right + half + tolerance;
      }
      if (!holds) {
        const shown = evaluation.rightScale === 0 ? 1 : 1 / evaluation.rightScale;
        const mid = ((lo + hi) / 2) * shown;
        problems.push(
          `${where}: "${match[0]}" - the left side comes to ${+mid.toFixed(Math.max(decimals(rightText), 2))} ` +
            `(${+(lo * shown).toFixed(4)} to ${+(hi * shown).toFixed(4)} from the printed digits), not ${rightText}${rightUnitWritten}`,
        );
      }
    }
    // a remainder, as concept pages print it ("29 mod 8 = 5"): whole numbers, exact
    for (const match of line.matchAll(MOD)) {
      checked++;
      const a = Number((match[1] ?? "").replace(/,/g, ""));
      const b = Number(match[2]);
      const r = Number(match[3]);
      if (b === 0 || a % b !== r) {
        problems.push(`${where}: "${match[0]}" - ${a} mod ${b} is ${b === 0 ? "undefined" : a % b}, not ${r}`);
      }
    }
  }
  return { checked, problems };
}
