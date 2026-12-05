<script lang="ts">
  import Chevron from '../components/Chevron.svelte';
  import Icon from '../components/Icon.svelte';
  import { duration, tokens } from './numbers';
  import Prose from './Prose.svelte';
  import { subagents } from './subagents.svelte';
  import type { Notice } from './units';

  /**
   * A line nobody typed: an external delivery, a scheduled fire, or a failure
   * the workspace reported.
   *
   * **The row is a tool row, and the level is its glyph.** Three shapes - a
   * circle, a triangle, a circle with an exclamation - carry info, warning
   * and error where a bold word used to, because a notice sits among the calls
   * and a second system inside the group reads as one (the maintainer, 2026-10-30). The
   * shapes differ, so the level is not carried by colour alone, and the
   * glyph's own name says it to a screen reader.
   *
   * **The words wrap rather than clamp, except where the row carries a body.**
   * A call's title may ellipsize because the call still opens onto its input;
   * a notice's text IS the message, and a narrow row that clipped it would
   * leave the retry reason or a failure's next steps unreadable. A plain
   * notice therefore is not a disclosure at all: it is the closed row,
   * static, with no chevron to promise a body. **A body-carrying notice is
   * the one exception**: a task ending's line clamps - the transcript's
   * label, the card the agents strip reads, a bare "Agent finished" where a
   * held dispatch proves an agent but neither names it, or the ending's own
   * bounded preview where nothing proves one (`endingNotice`'s subagent
   * flag) - its status word rides the row as a chip, and the report it
   * carries is the body.
   *
   * **A provisional notice opens onto the frame's own facts.** A frame this
   * build has no face for yet draws as itself, marked with its own type, and
   * the open body lists what the frame carried as labelled values - the raw
   * JSON was the first cut's face, and a reader asked for the facts instead
   * (the maintainer, 2026-10-28). The frame itself stays one control further in, so the
   * decision about its real face is still made from what arrived (rule 25).
   */
  let { notice }: { notice: Notice } = $props();

  const glyph = $derived(
    notice.severity === 'warning' ? 'warning' : notice.severity === 'error' ? 'error' : 'info',
  );
  const tone = $derived(
    notice.severity === 'warning' ? ' warn' : notice.severity === 'error' ? ' err' : '',
  );
  /** Whether the row's provisional/marker arm opens: only a row with a raw
   * payload. The folded ending is a second disclosure through its own branch. */
  const opens = $derived(notice.raw !== undefined);

  /** Whether the row is open; a closed row carries its preview and nothing else. */
  let opened = $state(false);

  /** The raw frame is only rendered once its own control is open. */
  let rawOpen = $state(false);

  /**
   * The sub-agent card the ending's dispatch id joins.
   *
   * **The same card the agents strip reads**, so the ending row and the strip
   * can never disagree about which agent finished, whether it failed, or what
   * it spent. A page read off disk also has the transcript's generated label,
   * which names the agent without the card; the card fills the live path,
   * where the wire's summary is the report and carries no label.
   */
  const card = $derived(notice.agent == null ? undefined : subagents.by(notice.agent));

  /** The folded row's line: the transcript label, the card's name, a bare fallback. */
  const line = $derived(
    notice.label != null && notice.label !== ''
      ? notice.label
      : card !== undefined && card.name !== ''
        ? `Agent "${card.name}" finished`
        : notice.text,
  );

  /** The figures the agents strip shows for the same instance: tokens and time. */
  const figures = $derived(
    card === undefined || card.usage === null
      ? null
      : `${tokens(card.usage.total_tokens)} tokens \u{b7} ${duration(card.usage.duration_ms)}`,
  );
</script>

{#snippet head()}
  <!-- The glyph and the text travel as one piece: when the row is narrow the
       text wraps under its own glyph rather than leaving the glyph alone on a
       line, and the tails fall after the group. -->
  <span class="lead">
    <Icon name={glyph} class={`gl${tone}`} label={notice.severity} />
    <span class="tn">{notice.text}</span>
  </span>
  {#if notice.mark !== undefined}
    <span class="chip">{notice.mark}</span>
  {/if}
  {#if notice.chip !== undefined}
    <span class="chip">{notice.chip}</span>
  {/if}
  {#if notice.sub !== undefined}
    <span class="sub2">{notice.sub}</span>
  {/if}
{/snippet}

{#if notice.body !== undefined}
  <!-- **A folded ending draws as one row that names its ending.** A
       sub-agent's ending states which agent finished - the transcript's
       label, or the card the agents strip reads - with its status word as a
       chip and the card's tokens and duration after it; an ending nothing
       proves is an agent's draws its own bounded preview instead, and a
       proven one that neither the label nor the card names is the bare
       "Agent finished" (the module comment above). The report itself is the
       body behind the fold; drawn
       as the row's line it was pages of raw markdown mid-conversation, and a
       preview built out of it hid the one fact the row exists to state
       (#3206). -->
  <details class="leaf ending" bind:open={opened}>
    <summary>
      <span class="lead">
        <Icon name={glyph} class={`gl${tone}`} label={notice.severity} />
        <span class="tn">{line}</span>
      </span>
      {#if notice.status != null && notice.status !== ''}
        <span class="chip">{notice.status}</span>
      {/if}
      {#if figures !== null}
        <span class="sub2">{figures}</span>
      {/if}
      <Chevron />
    </summary>
    {#if opened}
      <div class="body">
        <Prose text={notice.body} report />
      </div>
    {/if}
  </details>
{:else if opens}
  <details class="leaf nrow">
    <summary>
      {@render head()}
      <Chevron />
    </summary>
    <div class="body">
      <div class="nbody">
        {#each notice.fields ?? [] as field, index (`${index}:${field.label}`)}
          <div class="nfact">
            <span class="k">{field.label}</span><span class="v">{field.value}</span>
          </div>
        {/each}
        <details class="raw" bind:open={rawOpen}>
          <summary><Chevron />raw payload</summary>
          {#if rawOpen}<pre>{notice.raw}</pre>{/if}
        </details>
      </div>
    </div>
  </details>
{:else}
  <!-- The one plain carrier allowed the frame's breaks: a marked body with no
       plumbing line, no command expansion, no heading and no call to claim it
       is a body, not a one-line summary (the maintainer, 2026-12-04). Every
       other plain notice is trimmed to its line. -->
  <div class="leaf nrow" class:multiline={notice.multiline === true}>
    <div class="rrow">{@render head()}</div>
  </div>
{/if}
