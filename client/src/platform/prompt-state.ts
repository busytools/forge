/**
 * The page's file prompt history-state keys, kept in a module with no Svelte
 * imports so every overlay that copies the current entry can drop them.
 */

/**
 * The history-state marker written on the entry the open prompt pushes. It
 * marks the entry; ownership and whether a close should pop are decided by
 * the token beside it.
 */
export const PROMPT_ENTRY = 'forgeFilePrompt';

/**
 * The history-state key carrying this open's token. Only an entry whose token
 * matches the module's held token is the open prompt's own, so a stale flag
 * left across a reload is foreign.
 */
export const PROMPT_TOKEN = 'forgeFilePromptToken';

/** A copy of `state` without the open prompt's history keys. */
export function withoutPromptState(state: Record<string, unknown>): Record<string, unknown> {
  const copy = { ...state };
  delete copy[PROMPT_ENTRY];
  delete copy[PROMPT_TOKEN];
  return copy;
}
