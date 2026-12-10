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
 * This reads the words only; it does not use the page's model.
 */

export interface ArithmeticText {
  where: string;
  text: string;
}

export interface ArithmeticResult {
  checked: number;
  problems: string[];
}

const NUM = String.raw`(?:\d{1,3}(?:,\d{3})+|\d+)(?:\.\d+)?`;
// compound units come before their prefixes, and x, :1 and % stay glued to the digits
const UNIT_BODY = String.raw`(?:\s?(?:mm|cm|m/s|km|kg|kHz|Hz|ms|m|g|°C|°|N·mm|N·m|N|s|frames/s|frames|calls|samples|count|teeth|links|bits|bytes|V|A|W|vph|rpm)|x|:1|%)?`;
const OPERAND = `${NUM}${UNIT_BODY}`;
const OP = String.raw`[+−×÷]|-(?=\s)|x|\/`;
const MOD = /(?<![\d,.])(\d{1,3}(?:,\d{3})+|\d+) mod (\d+) = (\d+)\b/g;
const EQ = new RegExp(`(${OPERAND}(?:\\s*(?:${OP})\\s*${OPERAND})+)\\s*=\\s*(${NUM})(${UNIT_BODY})`, "gu");

const AT_NUMBER = new RegExp(`^(${NUM})(${UNIT_BODY})`, "u");
const AT_OP = /^[+−×÷]|^-|^x|^\//;
const AT_SPACE = /^\s/;

type Interval = [number, number];

/** One printed operand: its value, the unit written after it and the bare digits. */
interface Operand {
  value: number;
  unit: string | null;
  text: string;
}

type Token = Operand | { op: string };

function num(text: string): number {
  return Number(text.replace(/,/g, ""));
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
};

/**
 * One value moved into a target unit, or null when the two units do not mix.
 * A bare number in a unit-bearing equation reads in the target unit. A unit
 * with no scale entry (frames, m/s, °C, ...) converts only to itself.
 */
function convert(value: number, from: string | null, to: string | null): number | null {
  if (from === to) return value;
  if (from === null || to === null) return value;
  const a = UNIT_SCALES[from];
  const b = UNIT_SCALES[to];
  if (a === undefined || b === undefined || a.family !== b.family) return null;
  return (value * a.toBase) / b.toBase;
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
    tokens.push({ value: num(text), unit: written.length === 0 ? null : written, text });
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

const IV: Record<string, (a: Interval, b: Interval) => Interval> = {
  "+": (a, b) => [a[0] + b[0], a[1] + b[1]],
  "−": (a, b) => [a[0] - b[1], a[1] - b[0]],
  "×": (a, b) => {
    const products = [a[0] * b[0], a[0] * b[1], a[1] * b[0], a[1] * b[1]];
    return [Math.min(...products), Math.max(...products)];
  },
  "÷": (a, b) => {
    const quotients = [a[0] / b[0], a[0] / b[1], a[1] / b[0], a[1] / b[1]];
    return [Math.min(...quotients), Math.max(...quotients)];
  },
};

function apply(op: string, a: Interval, b: Interval, problems: string[]): Interval {
  if (op === "÷" && b[0] <= 0 && b[1] >= 0) {
    problems.push("the divisor can be zero, so the quotient has no finite range");
    return [-Infinity, Infinity];
  }
  const fn = IV[op];
  if (fn === undefined) return [NaN, NaN];
  return fn(a, b);
}

interface Evaluation {
  interval: Interval;
  exact: boolean;
  problems: string[];
}

/** The left side's interval, × and ÷ before + and −, with sums unit-checked. */
function evaluate(left: string, rightUnit: string | null): Evaluation {
  const tokens = tokenize(left);
  const first = tokens?.[0];
  if (tokens === null || first === undefined || !("value" in first)) {
    return { interval: [NaN, NaN], exact: false, problems: [] };
  }
  const exact = !tokens.some(
    (token) => "op" in token && (token.op === "×" || token.op === "÷"),
  );
  const target = exact ? rightUnit ?? first.unit ?? null : null;
  const problems: string[] = [];
  if (exact) {
    for (const token of tokens) {
      if (!("value" in token) || token.unit === null || target === null) continue;
      if (convert(token.value, token.unit, target) === null) {
        problems.push(`the sum mixes ${token.unit} and ${target}; convert the operands to one unit`);
        break;
      }
    }
  }
  const valueOf = (operand: Operand): Interval => {
    const value = convert(operand.value, operand.unit, target);
    if (value === null) return [NaN, NaN];
    if (exact) return [value, value];
    const half = convert(0.5 * 10 ** -decimals(operand.text), operand.unit, null);
    if (half === null) return [NaN, NaN];
    return [value - half, value + half];
  };
  let current = valueOf(first);
  let sign = "+";
  const terms: [string, Interval][] = [];
  for (let i = 1; i < tokens.length; i += 2) {
    const opToken = tokens[i];
    const numberToken = tokens[i + 1];
    if (
      opToken === undefined || numberToken === undefined ||
      !("op" in opToken) || !("value" in numberToken)
    ) {
      return { interval: [NaN, NaN], exact, problems };
    }
    const next = valueOf(numberToken);
    if (opToken.op === "×" || opToken.op === "÷") {
      current = apply(opToken.op, current, next, problems);
    } else {
      terms.push([sign, current]);
      sign = opToken.op;
      current = next;
    }
  }
  terms.push([sign, current]);
  const head = terms[0];
  if (head === undefined) return { interval: [NaN, NaN], exact, problems };
  let total = head[1];
  for (const [termSign, term] of terms.slice(1)) total = apply(termSign, total, term, problems);
  return { interval: total, exact, problems };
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
      const rightUnitText = (match[3] ?? "").trim();
      const rightUnit = rightUnitText.length === 0 ? null : rightUnitText;
      const evaluation = evaluate(left, rightUnit);
      checked++;
      if (evaluation.problems.length > 0) {
        for (const problem of evaluation.problems) {
          problems.push(`${where}: "${match[0]}" - ${problem}`);
        }
        continue;
      }
      const right = num(rightText);
      const [lo, hi] = evaluation.interval;
      let holds: boolean;
      if (evaluation.exact) {
        const tolerance = toleranceFor(lo, hi, right);
        holds = Math.abs(hi - right) <= tolerance;
      } else {
        const half = 0.5 * 10 ** -decimals(rightText);
        const tolerance = toleranceFor(lo, hi, right, half);
        holds = hi >= right - half - tolerance && lo < right + half + tolerance;
      }
      if (!holds) {
        const mid = (lo + hi) / 2;
        problems.push(
          `${where}: "${match[0]}" - the left side comes to ${+mid.toFixed(Math.max(decimals(rightText), 2))} ` +
            `(${+lo.toFixed(4)} to ${+hi.toFixed(4)} from the printed digits), not ${rightText}${rightUnit ?? ""}`,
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
