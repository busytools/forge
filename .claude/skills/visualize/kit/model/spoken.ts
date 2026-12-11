/**
 * Spoken text: what the voice synthesizes, kept apart from the crisp caption.
 * The lexicon fixes the words a TTS engine gets wrong, then the normalizer
 * ported from the source's studio-voice script turns symbols and units into
 * words a reader hears rather than sees.
 */

export type Lexicon = Record<string, string>;

const LETTER: Record<string, string> = {
  A: "ay", B: "bee", C: "see", D: "dee", E: "ee", F: "eff", G: "jee",
  H: "aitch", I: "eye", J: "jay", K: "kay", L: "ell", M: "em", N: "en",
  O: "oh", P: "pee", Q: "cue", R: "ar", S: "ess", T: "tee", U: "you",
  V: "vee", W: "double you", X: "ex", Y: "why", Z: "zee",
};

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

/**
 * Substitute every lexicon entry in one pass: whole-word, case-insensitive,
 * longest key first, so "MCP server" wins over "MCP". Keys are matched as
 * whole words in the Unicode sense, so a key may end in punctuation.
 */
export function applyLexicon(text: string, lexicon: Lexicon): string {
  const keys = Object.keys(lexicon)
    .filter((key) => key.trim().length > 0)
    .sort((a, b) => b.length - a.length);
  if (keys.length === 0) return text;
  const pattern = new RegExp(
    `(?<![\\p{L}\\p{N}_])(?:${keys.map(escapeRegExp).join("|")})(?![\\p{L}\\p{N}_])`,
    "giu",
  );
  return text.replace(pattern, (match) => {
    const key = keys.find((candidate) => candidate.toLowerCase() === match.toLowerCase());
    if (key === undefined) return match;
    return lexicon[key] ?? match;
  });
}

/**
 * The source's spoken normalizer: phonetic markers, letter names, Big-O
 * notation, ratios, multipliers, units and comparison or arrow symbols.
 * The crisp text is never touched; only what the voice reads.
 */
export function normalizeSpoken(raw: string): string {
  let out = String(raw ?? "")
    .replace(/\[([^\]|]+)\|[^\]]+\]/g, (_, phrase: string) =>
      /^[A-Z]$/.test(phrase.trim()) ? LETTER[phrase.trim()] ?? phrase : phrase,
    )
    .replace(/\{([A-Z])\}/g, (_, letter: string) => LETTER[letter] ?? letter)
    .replace(/\{([^}]+)\}/g, "$1");

  out = out.replace(/\bO\(\s*([^)]+?)\s*\)/g, (_, inner: string) => {
    const expr = inner
      .replace(/\s+/g, " ")
      .trim()
      .replace(/\^2\b|²/g, " squared")
      .replace(/\^3\b|³/g, " cubed")
      .replace(/\s*\+\s*/g, " plus ");
    return `big O of ${expr}`;
  });

  out = out.replace(
    /(?<!\d:)\b(\d+(?:\.\d+)?)\s*:\s*(\d+(?:\.\d+)?)\b(?!:\d)/g,
    "$1 to $2",
  );

  out = out.replace(
    /(?<![A-Za-z0-9.])(\d+(?:\.\d+)?)\s*(?:×|(?<![A-Za-z])[xX](?![A-Za-z0-9]))/g,
    "$1 times",
  );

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

/** The lexicon's spoken forms, then the normalizer. What the voice reads. */
export function spokenText(narration: string, lexicon: Lexicon = {}): string {
  return normalizeSpoken(applyLexicon(narration, lexicon));
}
