/**
 * The follow circle's inline `bottom` offset above an in-flow pile.
 *
 * `pileHeight` is the published pile box height (`pileExtent`). `viewHeight`
 * is the measured scroller clientHeight, or `null` before the scroller
 * attaches or its observer first reads; a measured zero is a real height and
 * takes the clamp. `boxHeight` is the measured `.conv-body` height when the
 * box is mounted (it also holds any status banners above the scroller); with
 * none, the box arithmetic falls back to the scroller plus the pile and its
 * 8px bottom margin.
 */
export function followBottom(
  pileHeight: number,
  viewHeight: number | null,
  boxHeight: number | null,
): string | undefined {
  if (pileHeight <= 0) return undefined;
  const needed = pileHeight + 8 + 14;
  if (viewHeight === null) return `bottom: ${needed}px`;
  const box = boxHeight ?? viewHeight + pileHeight + 8;
  return `bottom: ${Math.max(14, Math.min(needed, box - 44 - 14))}px`;
}
