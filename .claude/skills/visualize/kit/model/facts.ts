import type { Fact, Sim, Unit } from "./types.ts";
import { formatFact, isUnit } from "./units.ts";

/** A printed number's hedge, as the words before it state it. */
export type Hedge = "approx" | "atleast" | "atmost" | null;

/** One fact of a model, looked up by its path. A missing or malformed path is a resolve error. */
export function fact(sim: Sim, path: string): Fact {
  const value = sim[path];
  if (value === undefined) throw new Error(`slot {${path}}: the model has no fact named "${path}"`);
  if (typeof value.value !== "number" || !Number.isFinite(value.value) || !isUnit(value.unit)) {
    throw new Error(`slot {${path}}: the model's "${path}" is not a fact (a finite value and a unit)`);
  }
  return value;
}

/** Every fact of a model as "path=value", sorted, for a failure message. */
export function describeFacts(sim: Sim): string {
  const entries = Object.entries(sim).sort(([a], [b]) => a.localeCompare(b));
  if (entries.length === 0) return "none";
  return entries.map(([path, value]) => `${path}=${formatFact(value)}`).join(", ");
}

const FAMILY: Partial<Record<Unit, string>> = {
  mm: "length",
  m: "length",
  ms: "time",
  s: "time",
  Hz: "frequency",
  kHz: "frequency",
};

const TO_BASE: Partial<Record<Unit, number>> = {
  mm: 0.001,
  m: 1,
  ms: 0.001,
  s: 1,
  Hz: 1,
  kHz: 1000,
};

/** A value moved between two units of the same family, or null when they do not convert. */
export function convertValue(value: number, from: Unit, to: Unit): number | null {
  if (from === to) return value;
  const family = FAMILY[from];
  if (family === undefined || FAMILY[to] !== family) return null;
  const fromBase = TO_BASE[from];
  const toBase = TO_BASE[to];
  if (fromBase === undefined || toBase === undefined) return null;
  return (value * fromBase) / toBase;
}

/** What the audit knows about one number a reader sees. */
export interface Printed {
  value: number;
  /** The unit written after the number, or null when it is unitless. */
  unit: Unit | null;
  /** The precision quantum of the printed form: 0.01 for two decimals, 1 for a word count. */
  step: number;
  hedge: Hedge;
  /**
   * True when the `:1` unit was read from the words "to one" after a spelled
   * number. A range ends the same way ("the round trips fall from three to
   * one"), so that reading is a guess: the number is also tried without a
   * unit when the `:1` reading does not carry the fact.
   */
  ratioInWords?: boolean;
}

/** Float-noise tolerance at a value's own scale, far below any printed unit. */
function epsilonFor(...values: number[]): number {
  const scale = Math.max(1, ...values.map((value) => Math.abs(value)));
  return 32 * Number.EPSILON * scale;
}

/**
 * Whether a fact value is one the printed number's own rounding maps to it.
 * The rounding is half away from zero, so a tie lands on exactly one
 * neighbour: 2.5 prints as 3, and 3.5 prints as 4.
 */
function withinTick(value: number, candidate: number, half: number, epsilon: number): boolean {
  const lo = candidate - half;
  const hi = candidate + half;
  if (candidate > 0) return value >= lo - epsilon && value < hi - epsilon;
  if (candidate < 0) return value > lo + epsilon && value <= hi + epsilon;
  return value > lo + epsilon && value < hi - epsilon;
}

/**
 * Whether a printed number is the fact at the precision it is written to.
 * Units of one family convert (mm/m, ms/s, Hz/kHz), and the printed half-step
 * converts with the value, so a coarse unit cannot pass a fine fact; a
 * unitless number is compared as written. A hedge widens the match in its own
 * direction.
 */
export function matchesFact(printed: Printed, value: Fact): boolean {
  const printedUnit = printed.unit;
  const compare = (candidate: number, step: number): boolean => {
    const epsilon = epsilonFor(candidate, value.value);
    const distance = Math.abs(candidate - value.value);
    if (withinTick(value.value, candidate, step / 2, epsilon)) return true;
    if (printed.hedge === "approx") {
      return distance <= Math.max(step / 2, 0.05 * Math.abs(value.value));
    }
    if (printed.hedge === "atleast") {
      return candidate <= value.value + epsilon && candidate >= 0.8 * value.value;
    }
    if (printed.hedge === "atmost") {
      return candidate >= value.value - epsilon && candidate <= 1.25 * value.value;
    }
    return false;
  };
  if (printedUnit === null || printedUnit === "count") {
    return compare(printed.value, printed.step);
  }
  const converted = convertValue(printed.value, printedUnit, value.unit);
  if (converted !== null) {
    const step = convertValue(printed.step, printedUnit, value.unit) ?? printed.step;
    if (compare(converted, step)) return true;
  }
  // "to one" after a spelled number reads as a ratio's unit or as the end of
  // a range. When the words do not carry this fact as a ratio, the number
  // alone is tried, which is how that form read before "to one" was a unit.
  // The trade: a ratio with no :1 fact passes on a same-valued fact in
  // another unit.
  if (printedUnit === ":1" && printed.ratioInWords === true) {
    return compare(printed.value, printed.step);
  }
  return false;
}

export function matchesAny(printed: Printed, values: Fact[]): boolean {
  return values.some((value) => matchesFact(printed, value));
}
