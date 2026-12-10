/**
 * The effective-config document, as `crates/forge-primitives/src/settings.rs`
 * writes it and `crates/forge-workspace/src/settings.rs` builds it.
 *
 * Narrowed once here, where it enters: the shell's settings frame decodes
 * these types and never the raw frame. **The client reads one thing out of
 * the document - its own axes** - so a key is carried only when its value is
 * a string, and every other kind (numbers, lists, tables, sets, unset) is
 * dropped rather than modelled.
 */

/** One key whose value this client can apply. */
interface SettingsKey {
  path: string;
  value: string;
}

/** One area of the document, with the keys this client can apply. */
interface SettingsArea {
  id: string;
  keys: SettingsKey[];
}

export interface SettingsDocument {
  areas: SettingsArea[];
}

/**
 * The whole document, or `null` when the frame is not one. A document this
 * client cannot read is drawn as a failed read, not as an empty config.
 */
export function settingsDocumentFrom(value: unknown): SettingsDocument | null {
  const root = narrow(value);
  if (root === null) return null;
  // A frame whose `areas` is not an array of objects is one this client
  // cannot read. Letting it through as an empty list would draw a failed
  // read as a config that declares nothing.
  if (!Array.isArray(root.areas) || !root.areas.every((area) => narrow(area) !== null)) {
    return null;
  }
  return {
    areas: root.areas.map((area, index) => areaFrom(area, index)),
  };
}

function areaFrom(value: unknown, index: number): SettingsArea {
  const area = narrow(value) ?? {};
  return {
    id: str(area.id) ?? `area-${index}`,
    keys: arrayOf(area.keys).flatMap(keyFrom),
  };
}

function keyFrom(value: unknown): SettingsKey[] {
  const key = narrow(value);
  if (key === null) return [];
  const path = str(key.path);
  const held = key.value;
  return path === null || typeof held !== 'string' ? [] : [{ path, value: held }];
}

function narrow(value: unknown): Record<string, unknown> | null {
  if (typeof value !== 'object' || value === null || Array.isArray(value)) return null;
  return value as Record<string, unknown>;
}

function str(value: unknown): string | null {
  return typeof value === 'string' ? value : null;
}

function arrayOf(value: unknown): unknown[] {
  return Array.isArray(value) ? value : [];
}
