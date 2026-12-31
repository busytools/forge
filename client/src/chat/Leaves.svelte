<script lang="ts">
  import Call from './Call.svelte';
  import type { DispatchAccess } from './dispatches.svelte';
  import Hook from './Hook.svelte';
  import HookFoot from './HookFoot.svelte';
  import Hooks from './Hooks.svelte';
  import HookGroup from './HookGroup.svelte';
  import Inbound from './Inbound.svelte';
  import { opensByDefault, type ToolLeaf } from './leaves';
  import Nudge from './Nudge.svelte';
  import PeerRow from './PeerRow.svelte';
  import Procedure from './Procedure.svelte';
  import Thought from './Thought.svelte';
  import { rowKey, rowKeys, type WorkRow } from './units';

  /**
   * A stretch of the turn's work: every call, message and thought on its own
   * row behind a rail, in the order it arrived.
   *
   * **No grouping, and the list only appends.** A kind is not a row of its
   * own: the kind's glyph rides the row that draws it, and a row that takes
   * one never moves - so nothing rearranges under the reader and no header
   * sits above anything.
   *
   * **A message is a tool row, and so is a thought.** They carry no tint, no
   * border and no colour of their own - the same rows and marks a run of calls
   * draws - which is what makes traffic and reasoning read as the same system
   * rather than as a second one. The row's mark says what kind of thing it is;
   * a peer row's mark says which way the message went, and a thought row reads
   * as the model talking to itself.
   */
  let {
    rows,
    dispatch = null,
    vaultAskPending = true,
    onreadoutput = null,
    onwatchoutput = null,
  }: {
    rows: WorkRow[];
    /** Passed straight through: a dispatch row's on-demand transcript. */
    dispatch?: DispatchAccess | null;
    /** Whether the seat holds a vault ask, passed through to every call row. */
    vaultAskPending?: boolean;
    /** Passed straight through: a call row's ask for its own output. */
    onreadoutput?: ((callId: string, final?: boolean) => void) | null;
    /** Passed straight through: a call row's watch on a running call's output. */
    onwatchoutput?: ((callId: string, watch: boolean) => void) | null;
  } = $props();

  /** The rows with the name the list keys each by, which no two share. */
  const keyed = $derived.by(() => {
    const names = rowKeys(rows);
    return rows.map((row, at) => ({ key: names[at] ?? rowKey(row), row }));
  });

  /** Whether a call's body is drawn without being asked for: the leaf's own rule. */
  function opens(call: ToolLeaf): boolean {
    return opensByDefault(call.name, call.body, call.decision, call.bashDiff ?? null);
  }
</script>

<div class="leaves">
  {#each keyed as { key, row } (key)}
    {#if row.tag === 'call'}
      <Call
        call={row.leaf}
        k={row.key}
        open={opens(row.leaf)}
        {dispatch}
        {vaultAskPending}
        {onreadoutput}
        {onwatchoutput}
      />
    {:else if row.tag === 'hook'}
      <Hook run={row.run} />
    {:else if row.tag === 'hookgroup'}
      <HookGroup group={row} />
    {:else if row.tag === 'hookbatch'}
      <Hooks batch={row} />
    {:else if row.tag === 'hookfoot'}
      <HookFoot foot={row} />
    {:else if row.tag === 'inbound'}
      <Inbound {row} />
    {:else if row.tag === 'thought'}
      <Thought text={row.text} />
    {:else if row.tag === 'nudge'}
      <Nudge text={row.text} />
    {:else if row.tag === 'procedure'}
      <Procedure text={row.text} open={row.open === true} />
    {:else if row.tag === 'card'}
      <PeerRow card={row.card} />
    {/if}
  {/each}
</div>
