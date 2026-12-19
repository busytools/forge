/**
 * The human word a vault batch row's tool wears in place of the wire name.
 *
 * The client decides how a tool name appears (the two-stacks rule): the core
 * sends `vault__update`, the row reads `update`. One map, so the single vault
 * card can adopt the same words later without a second table. An unknown tool
 * keeps its own tail words rather than showing the prefix; an empty tool name
 * yields no label and the row draws no chip.
 */
export interface VaultVerb {
  label: string;
  destructive: boolean;
}

// A Map, not an object literal: a wire tool named `constructor` or
// `__proto__` must take the tail-words fallback, not find Object.prototype
// through the lookup.
const LABELS = new Map<string, string>([
  ['vault__search', 'search'],
  ['vault__get', 'read'],
  ['vault__create', 'create'],
  ['vault__update', 'update'],
  ['vault__trash', 'trash'],
  ['vault__restore', 'restore'],
  ['vault__fill', 'fill'],
  ['vault__attachment_get', 'save file'],
  ['vault__attachment_put', 'upload'],
  ['vault__folder_list', 'list folders'],
  ['vault__folder_create', 'new folder'],
  ['vault__folder_update', 'rename folder'],
  ['vault__folder_delete', 'delete folder'],
]);

const DESTRUCTIVE = new Set(['vault__trash', 'vault__folder_delete']);

export function vaultVerb(tool: string): VaultVerb {
  const name = tool.trim();
  return {
    label:
      LABELS.get(name) ??
      name
        .replace(/^vault__/, '')
        .replaceAll('_', ' ')
        .trim(),
    destructive: DESTRUCTIVE.has(name),
  };
}
