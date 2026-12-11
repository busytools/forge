<script lang="ts">
  import { untrack } from 'svelte';
  import { Virtualizer, type VirtualizerHandle } from 'virtua/svelte';

  import Icon from '../components/Icon.svelte';
  import { HEADINGS, LIST_ID, mark, rowId, type Offer, type Row } from './autocomplete';

  let {
    offer,
    marked = 0,
    onpick,
  }: {
    offer: Offer;
    /** Which row a key would take, which is the first until one moves it. */
    marked?: number;
    onpick: (at: number) => void;
  } = $props();

  const heading = $derived(HEADINGS[offer.kind]);
  /** The virtualiser, which owns the offsets a mark move has to reach. */
  let list = $state<VirtualizerHandle | null>(null);
  /** The window the rows scroll in, whose first measured size a restore waits for. */
  let rows = $state<HTMLDivElement | null>(null);

  /**
   * The size an unmeasured row is placed at, in pixels: one single-line row of
   * the default type scale - 15.5px at the body's 1.5 line-height (23.25px)
   * plus the row's 10px of vertical padding. Virtua replaces it with each row's
   * own measured height as it draws.
   *
   * Without the hint, virtua seeds unmeasured rows at 40px and only replaces
   * that seed with the median of measured sizes once some rows report, so a
   * long list's first frame and its scroll thumb are wrong for longer than at
   * this estimate - and a drag to the end can stop short of the last row while
   * the height is still growing.
   *
   * The source headings are shorter (27.75px); the rows dominate a long list,
   * and the hint is a first-frame placement rather than a lasting size.
   */
  const ROW_ESTIMATE_PX = 33.25;

  /**
   * One item of the virtual list: a group heading, or a candidate row.
   *
   * A row is keyed by the value it inserts, so two rows inserting the same
   * value would collide. The command list shadows names to one row and file
   * paths are keyed by their path; the agent and session rows carry the wire
   * catalogue's own names and ids. The emoji aliases that share a glyph never
   * match one query together.
   */
  type Item =
    | { key: string; title: string; row: null; at: null; source: null }
    | { key: string; title: null; row: Row; at: number; source: string | null };

  /**
   * The rows flattened with their headings into the one list the virtualiser
   * scrolls. Every match is an item, so the header's count, the mark's range
   * and the rows a reader can scroll to are the same set; the window bounds
   * what is drawn, not what exists. A row carries the heading it is drawn
   * under, so its screen-reader name can repeat it: the headings are items of
   * a flat list, and nothing else groups them.
   */
  const items = $derived.by((): Item[] => {
    const out: Item[] = [];
    for (const group of offer.groups) {
      if (group.title !== null) {
        out.push({
          key: `h:${group.title}:${group.from}`,
          title: group.title,
          row: null,
          at: null,
          source: null,
        });
      }
      for (const [at, row] of group.rows.entries()) {
        out.push({
          key: `r:${row.insert}`,
          title: null,
          row,
          at: group.from + at,
          source: group.title,
        });
      }
    }
    return out;
  });

  /**
   * The marked row's index in the virtual list, which counts the heading items
   * above it - the number `scrollToIndex` and `keepMounted` take, and not the
   * row number the mark itself holds. `-1` when no row carries the mark.
   */
  const markedIndex = $derived(items.findIndex((item) => item.at === marked && item.row !== null));

  /**
   * Which list is open: its kind, its query and how many rows matched, since a
   * frame can carry a fresh offer object with none of the three moved. A
   * rebuild that changes none of them - a reorder that keeps the count - is
   * left where the reader scrolled it. The token's own offset is not part of
   * it: the same matches under the same query are the same list wherever the
   * token sits.
   */
  const identity = $derived(`${offer.kind} ${offer.query} ${offer.rows.length}`);

  /**
   * Bring the marked row into view, which a key move or a query that rebuilds
   * the list under it can carry off screen.
   *
   * **`nearest` is the alignment that keeps a wheel scroll standing**: virtua
   * moves the offset only when the index sits above or below the window, and
   * leaves it alone while the row is inside.
   *
   * A window of none is virtua before its first measurement, where an index is
   * placed by the estimate alone and `nearest` against a zero window would
   * resolve to the row's end. A list that remounts with the mark already moved
   * (the composer's blocker unmounts the popover; the mark survives it) opens
   * on its marked row instead. **The restore waits for the scroller's own
   * report**: virtua writes its window size only from that ResizeObserver,
   * which reports after the mount frame's animation callbacks (measured in
   * Chromium), so a frame guess is deterministically early. The bounded frame
   * loop is the backstop for an observer that lands before virtua's has
   * written the size; it stops after 30 frames so a list that never measures
   * does not poll forever, while the observer stays live and a later report
   * still restores. A fresh list's mark is 0 and already on screen, so the
   * mount itself needs no scroll.
   */
  $effect(() => {
    void marked;
    // Read for the dependency alone: rows are rebuilt under a mark whose own
    // index never moved, which leaves it off screen with nothing to notice it.
    void identity;
    // The teardown is the effect's own return value, or Svelte never registers
    // it and an observer outlives the list it was watching.
    return untrack(() => {
      const held = list;
      const box = rows;
      const index = markedIndex;
      if (held === null || box === null || index < 0) return;
      if (held.getViewportSize() > 0) {
        held.scrollToIndex(index, { align: 'nearest' });
        return;
      }
      let frames = 30;
      let frame = 0;
      let watcher: ResizeObserver | null = null;
      const restore = (): void => {
        watcher?.disconnect();
        cancelAnimationFrame(frame);
        held.scrollToIndex(index, { align: 'nearest' });
      };
      const attempt = (): void => {
        if (held.getViewportSize() > 0) {
          restore();
          return;
        }
        cancelAnimationFrame(frame);
        frames -= 1;
        if (frames > 0) frame = requestAnimationFrame(attempt);
      };
      watcher = new ResizeObserver(() => {
        if (held.getViewportSize() > 0) attempt();
      });
      watcher.observe(box);
      frame = requestAnimationFrame(attempt);
      return () => {
        watcher?.disconnect();
        cancelAnimationFrame(frame);
      };
    });
  });
</script>

<div class="ac">
  <div class="h">
    <Icon name={heading.icon} />
    {heading.title}
    <!-- The count is the rows this list holds, which is every match: nothing
         is held back, so it is exactly the set a reader can reach. -->
    <span class="n">{offer.rows.length}</span>
  </div>
  <div
    class="rows"
    id={LIST_ID}
    role="listbox"
    aria-label={heading.title}
    tabindex="-1"
    aria-activedescendant={rowId(offer, marked)}
    bind:this={rows}
  >
    <!-- The whole list is the virtualiser's data, one item per heading and per
         candidate. Only the window is mounted, so the marked item is kept
         mounted explicitly: the field and the listbox name it as their active
         descendant, and an id absent from the document announces nothing.
         `ssrCount` seeds the window's first frame, before the observer
         reports, so the popover never opens as an empty box: 16 is the ten
         rows a 333px window holds at 33.25px plus virtua's own 200px buffer
         (about six rows). The prop is documented for SSR, but it is also what
         seeds a range for a client-only mount. **The Virtualizer sits directly
         inside `.rows` on purpose**: virtua takes its scroll element from the
         container's parent, so the element this component observes is the one
         virtua scrolls. The container and item elements virtua inserts carry
         no role, so the options stay owned by the listbox above them. -->
    <Virtualizer
      data={items}
      getKey={(item: Item) => item.key}
      itemSize={ROW_ESTIMATE_PX}
      ssrCount={16}
      keepMounted={markedIndex >= 0 ? [markedIndex] : []}
      itemProps={() => ({
        // A row the list has not measured is drawn rather than hidden: virtua
        // paints the slot and hides it until a height reports, and it lands
        // `itemProps`' style after its own, which is what makes this win. A
        // popover row is cheap enough to draw before its height is known.
        style: { visibility: 'visible' },
      })}
      bind:this={list}
    >
      {#snippet children(item: Item)}
        {#if item.row === null}
          <div class="grp">{item.title}</div>
        {:else}
          {@const parts = mark(item.row.text, offer.query)}
          <div
            class="it"
            class:sel={item.at === marked}
            role="option"
            id={rowId(offer, item.at)}
            aria-selected={item.at === marked}
            aria-setsize={offer.rows.length}
            aria-posinset={item.at + 1}
            tabindex="-1"
            onclick={() => onpick(item.at)}
            onkeydown={(event) => {
              if (event.key !== 'Enter' && event.key !== ' ') return;
              event.preventDefault();
              onpick(item.at);
            }}
          >
            <!-- The heading the row is grouped under, which the flat list has
                 no group element to announce: it rides the option's own name. -->
            {#if item.source !== null}
              <span class="sr">{item.source} </span>
            {/if}
            {#if item.row.glyph !== null}
              <span class="g">{item.row.glyph}</span>
            {/if}
            <span class="p"
              >{parts.before}{#if parts.hit !== ''}<em>{parts.hit}</em>{/if}{parts.after}</span
            >
            {#if item.row.detail !== ''}
              <span class="d">{item.row.detail}</span>
            {/if}
          </div>
        {/if}
      {/snippet}
    </Virtualizer>
  </div>
  <div class="keys">
    <span><kbd>↑</kbd><kbd>↓</kbd> select</span>
    <span><kbd>Enter</kbd> choose</span>
    <span><kbd>Esc</kbd> close</span>
  </div>
</div>
