/**
 * The spoken normalizer: technical, math and physics notation turned into
 * words the voice reads, ported from the source's studio-voice script. The
 * crisp caption is never touched, only what is synthesized.
 *
 * kit/model/spoken.ts carries the same pass for the build's text-hash check;
 * voice.test.ts pins the two together so they cannot drift.
 */

const LETTER: Record<string, string> = {
  A: "ay", B: "bee", C: "see", D: "dee", E: "ee", F: "eff", G: "jee",
  H: "aitch", I: "eye", J: "jay", K: "kay", L: "ell", M: "em", N: "en",
  O: "oh", P: "pee", Q: "cue", R: "ar", S: "ess", T: "tee", U: "you",
  V: "vee", W: "double you", X: "ex", Y: "why", Z: "zee",
};

export function normalizeSpoken(raw: string): string {
  let out = String(raw ?? "")
    // Explicit phonetic markers: [phrase|part], {A} letter names, {slot}.
    .replace(/\[([^\]|]+)\|[^\]]+\]/g, (_, phrase: string) => {
      const trimmed = phrase.trim();
      return /^[A-Z]$/.test(trimmed) ? LETTER[trimmed] ?? phrase : phrase;
    })
    .replace(/\{([A-Z])\}/g, (_, letter: string) => LETTER[letter] ?? letter)
    .replace(/\{([^}]+)\}/g, "$1");

  // Big-O complexity notation: O(1), O(n), O(log n), O(n log n), O(n^2).
  out = out.replace(/\bO\(\s*([^)]+?)\s*\)/g, (_, inner: string) => {
    const expr = inner
      .replace(/\s+/g, " ")
      .trim()
      .replace(/\^2\b|²/g, " squared")
      .replace(/\^3\b|³/g, " cubed")
      .replace(/\s*\+\s*/g, " plus ");
    return `big O of ${expr}`;
  });

  // Ratios such as 8:1, 1:1, 16:9 (skip timestamps like 12:30:45).
  out = out.replace(/(?<!\d:)\b(\d+(?:\.\d+)?)\s*:\s*(\d+(?:\.\d+)?)\b(?!:\d)/g, "$1 to $2");

  // Multipliers such as 26x, 30x, 2.5x (avoid hex like 0x1F or units like 16px).
  out = out.replace(
    /(?<![A-Za-z0-9.])(\d+(?:\.\d+)?)\s*(?:×|(?<![A-Za-z])[xX](?![A-Za-z0-9]))/g,
    "$1 times",
  );

  // Units and physics or math symbols.
  out = out
    .replace(/[Δ∆]P\b/g, "pressure drop")
    .replace(/(\d+(?:\.\d+)?)\s*[µμ]m\b/g, "$1 micrometers")
    .replace(/(?<![A-Za-z])[µμ]m\b/g, "micrometers")
    .replace(/(\d+(?:\.\d+)?)\s*kPa\b/g, "$1 kilopascals")
    .replace(/\bkPa\b/g, "kilopascals")
    .replace(/(\d+(?:\.\d+)?)\s*m\/s\b/g, "$1 meters per second")
    .replace(/\bm\/s\b/g, "meters per second")
    .replace(/(\d+(?:\.\d+)?)\s*mm\b/g, "$1 millimeters")
    .replace(/\bmm\b/g, "millimeters")
    .replace(/≥\s*/g, "at least ")
    .replace(/≤\s*/g, "at most ")
    .replace(/↔/g, " and ")
    .replace(/→/g, " to ");

  return out.replace(/\s+/g, " ").trim();
}
