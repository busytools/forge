/**
 * The page's file prompt history-state keys, kept in a module with no Svelte
 * imports so every overlay that copies the current entry can drop them.
 */

/** The history-state key the open prompt owns, so Back closes the prompt. */
export const PROMPT_ENTRY = 'forgeFilePrompt';

/** The history-state key carrying this open's token, so a stale flag is foreign. */
export const PROMPT_TOKEN = 'forgeFilePromptToken';

/** A copy of `state` without the open prompt's history keys. */
export function withoutPromptState(state: Record<string, unknown>): Record<string, unknown> {
  const copy = { ...state };
  delete copy[PROMPT_ENTRY];
  delete copy[PROMPT_TOKEN];
  return copy;
}
