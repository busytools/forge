/**
 * Which family a call belongs to, and the word its row carries.
 *
 * **This vocabulary is the fold's, and it is the only one.** The grouping was
 * the server's until it moved here, and the table below is that table moved
 * rather than a second naming of it: every row of the chat describes the same
 * tool with the same word or they describe it two ways.
 *
 * A family is a concept and a glyph is one rendering of it, so the sprite a
 * row draws is chosen here from the family and never stored beside it.
 */

/** The group a call's row is summarised under. */
export type Family =
  | 'read'
  | 'search'
  | 'bash'
  | 'web'
  | 'lsp'
  | 'skill'
  | 'toolsearch'
  | 'config'
  | 'worktree'
  | 'tool'
  /** A question's own row, which the fold normally draws as its card. */
  | 'question'
  /** Every mutation, which the fold gives one row whatever tool it was. */
  | 'edit';

/**
 * The forge families whose results draw as a card of their own.
 *
 * One name per family rather than a second list: the family segment a tool
 * name carries IS the family (`tasks__update` is tasks), so a family added on
 * the server arrives here by being named. Forge's own tools are native bare
 * names now; a transcript recorded before the move carries the legacy
 * `mcp__forge__` prefix, which `forgeToolName` resolves to the same name.
 *
 * `agents__handoff` is the one exception, named in `forgeFamilyOf`: its verb
 * ends a seat rather than acting on a thread, so its family is `handoff`.
 */
export type ForgeFamily =
  | 'agents'
  | 'cron'
  | 'documents'
  | 'gotify'
  | 'handoff'
  | 'review'
  | 'settings'
  | 'slack'
  | 'tasks'
  | 'terminal'
  | 'vault'
  | 'voice';

/**
 * The families a `forge` call's name segment yields; `systemone` keeps its own
 * kind, and `handoff` comes from the exception in `forgeFamilyOf`.
 */
const FORGE_FAMILIES = new Set<string>([
  'agents',
  'cron',
  'documents',
  'gotify',
  'review',
  'settings',
  'slack',
  'tasks',
  'terminal',
  'vault',
  'voice',
]);

/** The prefix a bare forge tool name carries: the families plus systemone. */
const FORGE_PREFIXES = new Set<string>([...FORGE_FAMILIES, 'systemone']);

/**
 * A forge tool's own name, for either spelling the wire carries, or `null`
 * for every other call.
 *
 * Forge's tools are native bare names now (`tasks__update`, `browser_navigate`,
 * `systemone__ask_noul`), while a transcript recorded before the move names
 * the same tool through the in-process MCP server
 * (`mcp__forge__tasks__update`). Both resolve to the tool's own name; a
 * built-in and another server's MCP tool are `null`.
 */
export function forgeToolName(name: string): string | null {
  const parts = mcpParts(name);
  if (parts !== null) return parts.server === 'forge' ? parts.tool : null;
  if (name.startsWith('browser_')) return name;
  const cut = name.indexOf('__');
  if (cut <= 0) return null;
  return FORGE_PREFIXES.has(name.slice(0, cut)) ? name : null;
}

/**
 * The forge family a tool belongs to, or `null` for every other call.
 *
 * A forge tool name is `<family>__<verb>` for every family but the decisions,
 * so the family is the first segment of its own name (`tasks__update` is
 * tasks) - read from the name rather than matched against a list of 30 tool
 * names, because the verb is the card's business and the family is not. A
 * legacy `mcp__forge__` spelling resolves through `forgeToolName` first.
 */
export function forgeFamilyOf(name: string): ForgeFamily | null {
  const tool = forgeToolName(name);
  if (tool === null) return null;
  // **The handoff is its own family, not a thread call.** `agents__handoff`
  // ends a seat: a row that says `threads` describes the wrong thing, and the
  // handoff mark is its own.
  if (tool === 'agents__handoff') return 'handoff';
  const cut = tool.indexOf('__');
  if (cut <= 0) return null;
  const family = tool.slice(0, cut);
  return FORGE_FAMILIES.has(family) ? (family as ForgeFamily) : null;
}

/**
 * The class a row belongs to, which is what a view picks its glyph from.
 *
 * A label alone cannot tell a server named `read` from the read family, which
 * is why a server row and a family row are told apart here rather than by
 * comparing words.
 */
export type KindRow =
  | { kind: 'family'; family: Family }
  | { kind: 'forge'; family: ForgeFamily }
  | { kind: 'browser' }
  | { kind: 'mcp' }
  | { kind: 'systemone' };

/**
 * Whether a call drives the sessions' browser.
 *
 * **Its own kind, not the driver's.** These used to come over the wire under
 * the `playwright` server name, which is plumbing: the browser is the server's
 * own, and a row that says `playwright:` names the wrong thing. A name is a
 * browser call whatever server carried it - `mcp__playwright__browser_click`,
 * the bare `browser_navigate`, and the legacy `mcp__forge__browser_navigate`
 * alike.
 */
export function isBrowserTool(name: string): boolean {
  const tool = mcpParts(name)?.tool ?? name;
  return tool.startsWith('browser_');
}

/** The verb a browser tool carries: `browser_navigate` is `navigate`. */
export function browserVerb(name: string): string {
  const tool = mcpParts(name)?.tool ?? name;
  return tool.slice('browser_'.length);
}

/** A call's status, as the wire writes it. */
export type CallStatus = 'pending' | 'in_progress' | 'completed' | 'failed' | 'killed';

/**
 * The four tools the fold draws as one `edit` row.
 *
 * **A mutation, as this predicate means it, edits a body the fold shows** -
 * its diff, its opened-by-default body, its mark. `Move` belongs in the same
 * ROW without being one: it carries a source and a destination, no diff and
 * no body, so it is named in `familyOf` instead (#1188).
 */
const MUTATIONS = new Set(['Edit', 'Write', 'MultiEdit', 'NotebookEdit']);

/** Whether a call is a mutation. */
export function isEdit(name: string): boolean {
  return MUTATIONS.has(name);
}

/**
 * The System One decisions, which draw as a family of their own rather than
 * under the forge rows every other tool of forge's shares: a reader scanning
 * for what the session decided must not find the three mixed among its cron
 * and peer calls.
 */
const DECISION_TOOLS = new Set([
  'systemone__ask_noul',
  'systemone__ask_choice',
  'systemone__ask_score',
]);

/** Whether a call is one of the System One decisions, in either spelling. */
export function isDecisionTool(name: string): boolean {
  const tool = forgeToolName(name);
  return tool !== null && DECISION_TOOLS.has(tool);
}

/** A server-side tool's own parts, for a name shaped `mcp__<server>__<tool>`. */
export function mcpParts(name: string): { server: string; tool: string } | null {
  if (!name.startsWith('mcp__')) return null;
  const rest = name.slice('mcp__'.length);
  const cut = rest.indexOf('__');
  if (cut <= 0) return null;
  return { server: rest.slice(0, cut), tool: rest.slice(cut + 2) };
}

/** The family a tool name belongs to. */
export function familyOf(name: string): Family {
  if (isEdit(name)) return 'edit';
  const named: Record<string, Family> = {
    Read: 'read',
    Glob: 'search',
    Grep: 'search',
    LS: 'search',
    Bash: 'bash',
    WebFetch: 'web',
    web_fetch: 'web',
    WebSearch: 'web',
    web_search: 'web',
    LSP: 'lsp',
    Skill: 'skill',
    advisor: 'skill',
    ToolSearch: 'toolsearch',
    tool_search_tool_regex: 'toolsearch',
    tool_search_tool_bm25: 'toolsearch',
    ExitPlanMode: 'config',
    EnterPlanMode: 'config',
    Config: 'config',
    // Named rather than a mutation: one row and glyph with the edits, and no
    // diff or body for `isEdit` to claim (#1188).
    Move: 'edit',
    EnterWorktree: 'worktree',
    ExitWorktree: 'worktree',
    AskUserQuestion: 'question',
  };
  return named[name] ?? 'tool';
}

/** The row a call is summarised under. */
export function rowOf(name: string): KindRow {
  if (isDecisionTool(name)) return { kind: 'systemone' };
  if (isBrowserTool(name)) return { kind: 'browser' };
  const family = forgeFamilyOf(name);
  if (family !== null) return { kind: 'forge', family };
  if (mcpParts(name) !== null) return { kind: 'mcp' };
  return { kind: 'family', family: familyOf(name) };
}

/**
 * The sprite a forge family draws.
 *
 * Every one is a shipped id except `review` and `handoff`: the mock's Lucide
 * git-pull-request, and the two exchanging arrows this work added to the sprite
 * for the exit call's row.
 */
const FORGE_GLYPH: Record<ForgeFamily, string> = {
  agents: 'subagents',
  cron: 'schedules',
  documents: 'file',
  gotify: 'gotify',
  handoff: 'handoff',
  review: 'review',
  settings: 'settings',
  slack: 'slack',
  tasks: 'tasks',
  terminal: 'square-terminal',
  vault: 'vault',
  voice: 'sound',
};

/**
 * The sprite each family draws.
 *
 * Three families draw a symbol of a nearer name than their own, because the
 * family words name no sprite: bash is the boxed terminal, config the settings
 * gear, and worktree a git branch.
 */
const FAMILY_GLYPH: Record<Family, string> = {
  read: 'read',
  search: 'search',
  bash: 'square-terminal',
  web: 'web',
  lsp: 'lsp',
  skill: 'skill',
  toolsearch: 'toolsearch',
  config: 'settings',
  worktree: 'git',
  tool: 'tool',
  question: 'question',
  edit: 'edit',
};

/** The sprite a row draws, by the class it belongs to. */
export function iconOf(row: KindRow): string {
  switch (row.kind) {
    case 'forge':
      return FORGE_GLYPH[row.family];
    case 'browser':
      return 'web';
    case 'mcp':
      return 'mcp';
    case 'systemone':
      return 'decide';
    case 'family':
      return FAMILY_GLYPH[row.family];
  }
}

/**
 * A task frame's own status word, as the call it belongs to is drawn.
 *
 * The same four words the view it replaced mapped to the same statuses: the
 * wire says `running` where the row says in progress, and `stopped` is its
 * word for a graceful cancel, which draws as the kill it is.
 *
 * **And one place it deliberately differs from that view.** An unrecognised
 * word is `null` here rather than that view's `Pending`, so the caller
 * keeps the status the call already had: a task whose update the page cannot
 * read is a task it does not know has ended, and drawing it as pending again
 * would walk a finished call back down.
 */
export function taskStatus(wire: string | null): CallStatus | null {
  switch (wire) {
    case 'running':
      return 'in_progress';
    case 'completed':
      return 'completed';
    case 'failed':
      return 'failed';
    case 'killed':
    case 'stopped':
      return 'killed';
    default:
      return null;
  }
}
