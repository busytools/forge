/**
 * Whether two narrowed values draw the same thing.
 *
 * **Identity first, content after.** The narrowing reuses every entry, list
 * and field a patch did not carry (`wire/stable.ts`), so the common case is
 * one reference comparison; a value the patch re-sent whole under the same
 * content is the one this walks, and it only walks the fields whose identity
 * moved.
 */
export function sameValue(left: unknown, right: unknown): boolean {
  if (left === right) return true;
  if (Array.isArray(left) || Array.isArray(right)) {
    if (!Array.isArray(left) || !Array.isArray(right) || left.length !== right.length) return false;
    return left.every((item, at) => sameValue(item, right[at]));
  }
  if (typeof left !== 'object' || left === null || typeof right !== 'object' || right === null) {
    return false;
  }
  const before = left as Record<string, unknown>;
  const after = right as Record<string, unknown>;
  const keys = Object.keys(before);
  if (keys.length !== Object.keys(after).length) return false;
  return keys.every((key) => key in after && sameValue(before[key], after[key]));
}

/**
 * How many held patches a draw names.
 *
 * **The count is the only fact a page draws of that list**, and the store
 * installs a fresh empty one on every `set` - so a gate comparing the list
 * itself would republish every whole read.
 */
export function patchCount(patches: unknown[] | undefined): number {
  return patches?.length ?? 0;
}
