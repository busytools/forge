/**
 * The human word a vault batch row's tool wears in place of the wire name.
 *
 * The client decides how a tool name appears (the two-stacks rule): the core
 * sends `vault__update`, the row reads `update`. One map, so the single vault
 * card can adopt the same words later without a second table. An unknown tool
 * keeps its own tail words rather than being dropped or showing the prefix.
 */
export interface VaultVerb {
  label: string;
  destructive: boolean;
}

const LABELS: Record<string, string> = {
  vault__search: 'search',
  vault__get: 'read',
  vault__create: 'create',
  vault__update: 'update',
  vault__trash: 'trash',
  vault__restore: 'restore',
  vault__fill: 'fill',
  vault__attachment_get: 'save file',
  vault__attachment_put: 'upload',
  vault__folder_list: 'list folders',
  vault__folder_create: 'new folder',
  vault__folder_update: 'rename folder',
  vault__folder_delete: 'delete folder',
};

const DESTRUCTIVE = new Set(['vault__trash', 'vault__folder_delete']);

export function vaultVerb(tool: string): VaultVerb {
  const label =
    LABELS[tool] ??
    tool
      .replace(/^vault__/, '')
      .replaceAll('_', ' ')
      .trim();
  return { label, destructive: DESTRUCTIVE.has(tool) };
}
