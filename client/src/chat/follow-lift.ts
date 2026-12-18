/**
 * The follow circle's inline `bottom` offset above an in-flow pile.
 *
 * `pileHeight` is the published pile box height (`pileExtent`). `viewHeight`
 * is the measured scroller clientHeight, or `null` before the scroller
 * attaches or its observer first reads; a measured zero is a real height and
 * takes the clamp. `roomHeight` is the measured clear room the circle may
 * occupy: the `.conv-body` height less everything above the scroller (the
 * box's top inset and any in-flow status banners), or `null` when no box is
 * mounted, where the arithmetic falls back to the scroller plus the pile and
 * its 8px bottom margin.
 */
export function followBottom(
  pileHeight: number,
  viewHeight: number | null,
  roomHeight: number | null,
): string | undefined {
  if (pileHeight <= 0) return undefined;
  const needed = pileHeight + 8 + 14;
  if (viewHeight === null) return `bottom: ${needed}px`;
  const room = roomHeight ?? viewHeight + pileHeight + 8;
  return `bottom: ${Math.max(14, Math.min(needed, room - 44 - 14))}px`;
}
