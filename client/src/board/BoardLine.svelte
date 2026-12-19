<script lang="ts">
  /**
   * One line of a window region: the row's short title, its owner or its one
   * reason, and its right-edge word (an age, or the queue's rank).
   *
   * **A row's front carries what a person acts on and nothing else.** The
   * title is the subject's first clause with the whole subject riding the
   * line, so the row's page - opened by the title - reads it whole; the why,
   * the links and the evidence are that page's business.
   */
  let {
    row,
    who = null,
    reason = null,
    right,
    onopen = null,
  }: {
    row: { id: string; title: string; subject: string };
    /** The owner cell: the label, whether its seat is live, and its page. */
    who?: { label: string; live: boolean; href: string | null } | null;
    /** The middle cell: the wait's words, or the measure the row is judged by. */
    reason?: string | null;
    /** The right edge: how long since it moved, or its rank in the queue. */
    right: string;
    onopen?: ((id: string, trigger: HTMLElement | null) => void) | null;
  } = $props();
</script>

<li class="w-line" class:two={who === null && reason === null}>
  <button
    type="button"
    class="w-link t"
    data-id={row.id}
    title={row.subject}
    onclick={(event) => onopen?.(row.id, event.currentTarget)}>{row.title}</button
  >
  {#if who !== null}
    {#if who.live && who.href !== null}
      <a class="w-who" href={who.href} title={who.label}><span class="w-who-n">{who.label}</span></a
      >
    {:else if who.live}
      <span class="w-who" title={who.label}><span class="w-who-n">{who.label}</span></span>
    {:else}
      <!-- An owner with no session behind it is named, never passed off as
           holding the row. **The state word sits outside the clipped label**:
           a long label may ellipsize, `gone` never does, so the state is
           carried in words however narrow the line gets. -->
      <span class="w-who w-gone" title="{who.label} gone"
        ><span class="w-who-n">{who.label}</span> gone</span
      >
    {/if}
  {:else if reason !== null}
    <!-- The reason clips at a narrow width; the whole of it rides the title,
         and the row's page states the wait whole. -->
    <span class="w-why" title={reason}>{reason}</span>
  {/if}
  <span class="age-r">{right}</span>
</li>
