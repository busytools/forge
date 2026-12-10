/**
 * The pronunciation lexicon: a root's lexicon.json maps a term to the form
 * the voice should say. The substitution is one pass, whole-word,
 * case-insensitive and longest key first, so "MCP server" wins over "MCP".
 *
 * kit/model/spoken.ts carries the same pass for the build's text-hash check;
 * voice.test.ts pins the two together so they cannot drift.
 */
import { existsSync, readFileSync } from "node:fs";
import { join } from "node:path";

export type Lexicon = Record<string, string>;

function escapeRegExp(value: string): string {
  return value.replace(/[.*+?^${}()|[\]\\]/g, "\\$&");
}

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
 * Read a lexicon file by path. A missing file is an empty lexicon; invalid
 * JSON is refused naming the path; a file that is not an object of
 * term-to-string entries is refused naming the path and the offending entry.
 * The build and the voice both read a root's lexicon through this one
 * function, so a hand-edited file cannot pass one reader and fail the other.
 */
export function readLexicon(path: string): Lexicon {
  if (!existsSync(path)) return {};
  let parsed: unknown;
  try {
    parsed = JSON.parse(readFileSync(path, "utf8"));
  } catch (error) {
    const reason = error instanceof Error ? error.message : String(error);
    throw new Error(`lexicon: ${path} is not valid JSON (${reason})`);
  }
  if (typeof parsed !== "object" || parsed === null || Array.isArray(parsed)) {
    throw new Error(`lexicon: ${path} must be a JSON object mapping terms to spoken forms`);
  }
  const lexicon: Lexicon = {};
  for (const [term, spoken] of Object.entries(parsed)) {
    if (term.trim().length === 0) throw new Error(`lexicon: ${path} has an empty term`);
    if (typeof spoken !== "string") {
      throw new Error(`lexicon: ${path} entry "${term}" must be a string`);
    }
    lexicon[term] = spoken;
  }
  return lexicon;
}

/** Read <root>/lexicon.json. */
export function loadLexicon(root: string): Lexicon {
  return readLexicon(join(root, "lexicon.json"));
}

/**
 * The wrong-lexicon fault (VIZ_FAULT=lexicon): every spoken form is changed,
 * so the manifest's text hashes disagree with the build's own spoken text.
 */
export function wrongLexicon(lexicon: Lexicon): Lexicon {
  const entries = Object.entries(lexicon);
  if (entries.length === 0) {
    throw new Error("lexicon: VIZ_FAULT=lexicon needs at least one lexicon.json entry");
  }
  const wrong: Lexicon = {};
  for (const [term, spoken] of entries) wrong[term] = `${spoken} wrong`;
  return wrong;
}
