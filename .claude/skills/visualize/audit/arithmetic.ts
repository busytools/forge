/**
 * Every piece of arithmetic a page prints, done again from the printed
 * numbers: "29 + 12 - 5 - 10 = 26 mm", "2.67 × 1.4 = 3.74", "3.74 ÷ 1.4 =
 * 2.67". Shares rounded one by one can stop adding up to the printed whole,
 * and no other check sees it because every printed number came from the
 * model.
 *
 * A sum or a difference must add up exactly as printed, because a reader
 * adds the digits. In a product or quotient each printed number stands for
 * any value that rounds to it, so the equation holds when some values within
 * half a unit of each printed digit satisfy it: interval arithmetic over the
 * left side must meet the right side's interval. This reads the words only;
 * it does not use the page's model.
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
const UNIT = String.raw`(?:\s?(?:mm|cm|m|km|g|kg|N|N·mm|s|ms|°|%|teeth|links|bits|bytes|V|A|W|vph|Hz|rpm|N·m))?`;
const OP = String.raw`[+−×÷]|-(?=\s)`;
const MOD = /(?<![\d,.])(\d{1,3}(?:,\d{3})+|\d+) mod (\d+) = (\d+)\b/g;
const EQ = new RegExp(`(${NUM}${UNIT}(?:\\s*(?:${OP})\\s*${NUM}${UNIT})+)\\s*=\\s*(${NUM})${UNIT}`, "g");

type Interval = [number, number];

function num(text: string): number {
  return Number(text.replace(/,/g, ""));
}

function decimals(text: string): number {
  return (text.split(".")[1] ?? "").length;
}

/** A printed number as the interval of values that round to it. */
function interval(text: string): Interval {
  const value = num(text);
  const half = 0.5 * 10 ** -decimals(text);
  return [value - half, value + half];
}

const IV: Record<string, (a: Interval, b: Interval) => Interval> = {
  "+": (a, b) => [a[0] + b[0], a[1] + b[1]],
  "−": (a, b) => [a[0] - b[1], a[1] - b[0]],
  "×": (a, b) => {
    const products = [a[0] * b[0], a[0] * b[1], a[1] * b[0], a[1] * b[1]];
    return [Math.min(...products), Math.max(...products)];
  },
  "÷": (a, b) => {
    if (b[0] <= 0 && b[1] >= 0) return [-Infinity, Infinity];
    const quotients = [a[0] / b[0], a[0] / b[1], a[1] / b[0], a[1] / b[1]];
    return [Math.min(...quotients), Math.max(...quotients)];
  },
};

function apply(op: string, a: Interval, b: Interval): Interval {
  const fn = IV[op];
  if (fn === undefined) return [NaN, NaN];
  return fn(a, b);
}

type Token = { n: string } | { op: string };

/** The left side's interval, × and ÷ before + and −. */
function evaluate(left: string, exact = false): Interval {
  const tokens: Token[] = [...left.matchAll(new RegExp(`(${NUM})|(${OP})`, "g"))].map((match) =>
    match[1] !== undefined
      ? { n: match[1] }
      : { op: match[2] === "-" ? "−" : match[2] ?? "" },
  );
  const value = (text: string): Interval => (exact ? [num(text), num(text)] : interval(text));
  const first = tokens[0];
  if (first === undefined || !("n" in first)) return [NaN, NaN];
  let current = value(first.n);
  let sign = "+";
  const terms: [string, Interval][] = [];
  for (let i = 1; i < tokens.length; i += 2) {
    const opToken = tokens[i];
    const numberToken = tokens[i + 1];
    if (
      opToken === undefined || numberToken === undefined ||
      !("op" in opToken) || !("n" in numberToken)
    ) {
      return [NaN, NaN];
    }
    const next = value(numberToken.n);
    if (opToken.op === "×" || opToken.op === "÷") {
      current = apply(opToken.op, current, next);
    } else {
      terms.push([sign, current]);
      sign = opToken.op;
      current = next;
    }
  }
  terms.push([sign, current]);
  const head = terms[0];
  if (head === undefined) return [NaN, NaN];
  let total = head[1];
  for (const [termSign, term] of terms.slice(1)) total = apply(termSign, total, term);
  return total;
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
      const right = match[2];
      if (left === undefined || right === undefined) continue;
      // a sum or difference must add up exactly as printed: a reader adds the digits, and
      // rounding each share on its own is the fault this exists for. A product or quotient may round.
      const exact = !/[×÷]/.test(left);
      const [lo, hi] = evaluate(left, exact);
      const [rightLo, rightHi] = exact ? [num(right) - 1e-9, num(right) + 1e-9] : interval(right);
      checked++;
      if (hi < rightLo - 1e-12 || lo > rightHi + 1e-12) {
        const mid = (lo + hi) / 2;
        problems.push(
          `${where}: "${match[0]}" - the left side comes to ${+mid.toFixed(Math.max(decimals(right), 2))} ` +
            `(${+lo.toFixed(4)} to ${+hi.toFixed(4)} from the printed digits), not ${right}`,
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
