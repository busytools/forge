/**
 * How a tool-search call reads on its row and in its open body.
 *
 * The call's input is { query, max_results }: a `select:` list of deferred
 * tools, or a keyword (or regex) search. Its result is an array of
 * `tool_reference` blocks naming the tools whose definitions loaded, a
 * string when nothing matched, or an object whose `matches` array names
 * them. Everything here is pure so the title path and
 * the leaf path share one answer.
 */

import { forgeToolName, mcpParts } from './families';

/** The wire names the deferred tool search goes by. */
const SEARCH_NAMES = new Set(['ToolSearch', 'tool_search_tool_regex', 'tool_search_tool_bm25']);

/** Whether a call is the deferred tool search. */
export function isToolSearch(name: string): boolean {
  return SEARCH_NAMES.has(name);
}

/** The query an input carries, trimmed, or '' when it carries none. */
export function queryOf(input: unknown): string {
  const query = (input as { query?: unknown } | null)?.query;
  return typeof query === 'string' ? query.trim() : '';
}

/** A wire tool name split into its row group and verb. */
interface ShortTool {
  /** The family word or server name the row groups under, or null for a bare name. */
  group: string | null;
  verb: string;
}

function splitTool(wire: string): ShortTool {
  const parts = mcpParts(wire);
  if (parts === null) return splitBareTool(wire);
  if (parts.server !== 'forge') {
    const verb = parts.tool.replaceAll('__', ' ').trim();
    return verb === '' ? { group: null, verb: wire } : { group: parts.server, verb };
  }
  const tool = parts.tool;
  if (tool.startsWith('browser__')) {
    const verb = tool.slice('browser__'.length).trim();
    return verb === '' ? { group: null, verb: wire } : { group: 'browser', verb };
  }
  if (tool.startsWith('browser_')) {
    const verb = tool.slice('browser_'.length).trim();
    return verb === '' ? { group: null, verb: wire } : { group: 'browser', verb };
  }
  const cut = tool.indexOf('__');
  if (cut < 0) {
    const verb = tool.trim();
    return verb === '' ? { group: null, verb: wire } : { group: 'forge', verb };
  }
  if (cut === 0) return { group: null, verb: wire };
  const family = tool.slice(0, cut);
  const verb = tool.slice(cut + 2).trim();
  return family.trim() === '' || verb === ''
    ? { group: null, verb: wire }
    : { group: family, verb };
}

/**
 * A bare wire name split the same way.
 *
 * Forge's own tools are bare names now (`vault__get`, `browser_navigate`),
 * and their family groups exactly as the legacy `mcp__forge__` spelling did.
 * A single-word bare name - a built-in, or any other call the forge families
 * do not claim - stays the one word it is.
 */
function splitBareTool(wire: string): ShortTool {
  if (wire.startsWith('browser__')) {
    const verb = wire.slice('browser__'.length).trim();
    return verb === '' ? { group: null, verb: wire } : { group: 'browser', verb };
  }
  if (wire.startsWith('browser_')) {
    const verb = wire.slice('browser_'.length).trim();
    return verb === '' ? { group: null, verb: wire } : { group: 'browser', verb };
  }
  const cut = wire.indexOf('__');
  if (cut <= 0 || forgeToolName(wire) === null) return { group: null, verb: wire };
  const family = wire.slice(0, cut);
  const verb = wire.slice(cut + 2).trim();
  return family.trim() === '' || verb === ''
    ? { group: null, verb: wire }
    : { group: family, verb };
}

/** How a wire tool name reads on the row (`vault__get` -> `vault get`). */
export function shortName(wire: string): string {
  const { group, verb } = splitTool(wire);
  return group === null ? verb : `${group} ${verb}`;
}

/** The bucket a tool counts under on a long select list. */
export function bucketOf(wire: string): string {
  const { group, verb } = splitTool(wire);
  return group ?? verb;
}

/**
 * The tool names a select: query asks for, in query order, or null for any
 * other query (a keyword search, or a select: that names nothing).
 */
export function selectNames(query: string): string[] | null {
  const typed = query.trim();
  if (!typed.startsWith('select:')) return null;
  const names = typed
    .slice('select:'.length)
    .split(',')
    .map((name) => name.trim())
    .filter((name) => name !== '');
  return names.length === 0 ? null : names;
}

/** A select list's tools as short names: a family once, its verbs in query order. */
function groupedNames(names: string[]): string {
  const groups: { key: string; label: string | null; verbs: string[] }[] = [];
  for (const wire of names) {
    const { group, verb } = splitTool(wire);
    const key = group ?? '';
    let held = groups.find((entry) => entry.key === key);
    if (held === undefined) {
      held = { key, label: group, verbs: [] };
      groups.push(held);
    }
    held.verbs.push(verb);
  }
  return groups
    .map((entry) =>
      entry.label === null ? entry.verbs.join(', ') : `${entry.label} ${entry.verbs.join(', ')}`,
    )
    .join(' \u{b7} ');
}

/** A long select list as its buckets with counts, in first-appearance order. */
function countedNames(names: string[]): string {
  const buckets: { bucket: string; count: number }[] = [];
  for (const wire of names) {
    const bucket = bucketOf(wire);
    const held = buckets.find((entry) => entry.bucket === bucket);
    if (held === undefined) buckets.push({ bucket, count: 1 });
    else held.count += 1;
  }
  return buckets.map((entry) => `${entry.bucket} ${entry.count}`).join(', ');
}

/** How many tools a select list spells out before it collapses to counts. */
const NAMES_LIMIT = 6;

/** A list of wire names as a row's tail: short names up to six, family counts past six. */
function listNames(names: string[], total: number): string {
  return total <= NAMES_LIMIT ? groupedNames(names) : countedNames(names);
}

/** The row title a tool-search query gives when no clean settled load replaces it: what it asked for (the base a clean settled keyword suffix is appended to). */
export function queryHeadline(query: string): string {
  const typed = query.trim();
  if (typed === '') return 'ToolSearch';
  const names = selectNames(typed);
  if (names === null) return `tool search \u{b7} '${typed}'`;
  return `select ${names.length} ${names.length === 1 ? 'tool' : 'tools'} \u{b7} ${listNames(names, names.length)}`;
}

/**
 * The row title a clean settled (completed, result present, not error, not
 * denied, not backgrounded) select call gives: what loaded, how many of the
 * asked total it was when it fell short, or that nothing loaded and what was
 * asked. Both arguments are wire names in their wire order; the collapse to
 * family counts follows the longer of the asked and loaded lists.
 */
export function selectTitle(asked: string[], loaded: string[]): string {
  const total = Math.max(asked.length, loaded.length);
  if (loaded.length === 0) return `nothing loaded \u{b7} asked ${listNames(asked, total)}`;
  const body = listNames(loaded, total);
  return loaded.length < asked.length
    ? `loaded ${loaded.length} of ${asked.length} tools \u{b7} ${body}`
    : `loaded ${loaded.length} ${loaded.length === 1 ? 'tool' : 'tools'} \u{b7} ${body}`;
}

/** What a settled completed keyword search adds to its title. */
export function keywordSuffix(loaded: number): string {
  return loaded === 0 ? ' \u{b7} no match' : ` \u{b7} ${loaded} matched`;
}

/** A loaded tool as the open body draws it: the short name and the wire name. */
export interface LoadedTool {
  short: string;
  wire: string;
}

/** The open body's payload for a tool-search call. */
export interface ToolSearchBody {
  query: string;
  loaded: LoadedTool[];
  note: string | null;
}

/**
 * The tool names a result loaded: the tool_reference blocks in array content
 * when any exist, else array matches on object content, else the structured
 * record's matches.
 */
export function loadedNames(content: unknown, record: unknown): string[] {
  if (Array.isArray(content)) {
    const carries = content.some(
      (block) =>
        block !== null &&
        typeof block === 'object' &&
        (block as { type?: unknown }).type === 'tool_reference',
    );
    if (carries) {
      return content
        .map((block) => block as { type?: unknown; tool_name?: unknown } | null)
        .filter(
          (block): block is { type: unknown; tool_name: string } =>
            block !== null &&
            typeof block === 'object' &&
            block.type === 'tool_reference' &&
            typeof block.tool_name === 'string' &&
            block.tool_name !== '',
        )
        .map((block) => block.tool_name);
    }
  } else if (content !== null && typeof content === 'object') {
    const matches = (content as { matches?: unknown }).matches;
    if (Array.isArray(matches)) {
      return matches.filter((name): name is string => typeof name === 'string' && name !== '');
    }
  }
  const matches = (record as { matches?: unknown } | null)?.matches;
  return Array.isArray(matches)
    ? matches.filter((name): name is string => typeof name === 'string' && name !== '')
    : [];
}

/**
 * What a tool-search call's open body carries: the raw query, the tools that
 * loaded, and any other text the result held (the no-match sentence, an
 * unknown or malformed block drawn as itself) so no result shape is dropped.
 */
export function bodyPayload(query: string, content: unknown, record: unknown): ToolSearchBody {
  const loaded = loadedNames(content, record).map((wire) => ({ short: shortName(wire), wire }));
  const notes: string[] = [];
  if (typeof content === 'string') {
    if (content.trim() !== '') notes.push(content);
  } else if (Array.isArray(content)) {
    for (const raw of content) {
      if (raw === null || typeof raw !== 'object') {
        const text = String(raw);
        if (text.trim() !== '') notes.push(text);
        continue;
      }
      const block = raw as { type?: unknown; text?: unknown; tool_name?: unknown };
      if (block.type === 'text') {
        if (typeof block.text === 'string' && block.text.trim() !== '') notes.push(block.text);
        else notes.push(JSON.stringify(raw));
        continue;
      }
      if (block.type === 'image') continue;
      if (block.type === 'tool_reference') {
        if (typeof block.tool_name !== 'string' || block.tool_name === '') {
          notes.push(JSON.stringify(raw));
        }
        continue;
      }
      notes.push(JSON.stringify(raw));
    }
  } else if (content !== null && content !== undefined) {
    const matches =
      typeof content === 'object' ? (content as { matches?: unknown }).matches : undefined;
    if (Array.isArray(matches)) {
      const rest: Record<string, unknown> = { ...(content as Record<string, unknown>) };
      delete rest['matches'];
      if (Object.keys(rest).length > 0) notes.push(JSON.stringify(rest));
      const malformed = matches.filter((name) => typeof name !== 'string' || name === '');
      if (malformed.length > 0) notes.push(JSON.stringify({ matches: malformed }));
    } else {
      notes.push(JSON.stringify(content));
    }
  }
  return { query: query.trim(), loaded, note: notes.length === 0 ? null : notes.join('\n') };
}
