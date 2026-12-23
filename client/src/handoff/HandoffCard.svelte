<script lang="ts">
  import type { Snippet } from 'svelte';

  import KindMark from './KindMark.svelte';
  import type { HandoffKind } from './ask';

  let {
    kind,
    title,
    reason,
    description,
    note = null,
    live = null,
    open = null,
    primary = null,
    notNow = null,
    fold = undefined,
  }: {
    kind: HandoffKind;
    title: string;
    reason: string;
    description: string;
    note?: string | null;
    live?: string | null;
    open?: { label: string; onpress: () => void } | null;
    primary?: { label: string; onpress: () => void } | null;
    notNow?: { onpress: () => void } | null;
    fold?: Snippet;
  } = $props();
</script>

<div class="hc" data-kind={kind}>
  <div class="hc-head">
    <span class="hc-kind" aria-hidden="true"><KindMark {kind} /></span>
    <span class="hc-tag">&#9888; needs you</span>
    <span class="hc-title">{title}</span>
    {#if fold !== undefined}<span class="hc-end">{@render fold()}</span>{/if}
  </div>
  {#if reason.trim() !== ''}<p class="hc-reason">{reason}</p>{/if}
  {#if note !== null && note.trim() !== ''}<p class="hc-note">
      What you said at the bar is in the chat's draft: {note}
    </p>{/if}
  {#if live !== null}
    <p class="hc-live" role="status">{live}</p>
  {:else}
    <p class="hc-desc">{description}</p>
    <div class="hc-acts">
      {#if open !== null}
        <button class="btn p" data-act="open" onclick={open.onpress}>{open.label}</button>
      {/if}
      {#if primary !== null}
        <button class="btn" data-act="primary" onclick={primary.onpress}>{primary.label}</button>
      {/if}
      {#if notNow !== null}
        <button class="btn d" data-act="notnow" onclick={notNow.onpress}>Not now</button>
      {/if}
    </div>
  {/if}
</div>

<style>
  .hc {
    display: flex;
    flex-direction: column;
    gap: 6px;
    min-width: 0;
  }
  .hc-head {
    display: flex;
    align-items: center;
    gap: 8px;
  }
  .hc-kind {
    width: 26px;
    height: 26px;
    border-radius: 8px;
    border: 1px solid var(--line);
    background: var(--s1);
    display: inline-grid;
    place-items: center;
    color: var(--muted);
    flex: none;
  }
  .hc-tag {
    font-family: var(--mono);
    font-size: 11.5px;
    color: var(--warn);
    white-space: nowrap;
    flex: none;
  }
  .hc-title {
    font-family: var(--mono);
    font-size: 12.5px;
    color: var(--muted);
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
    min-width: 0;
  }
  .hc-end {
    margin-left: auto;
    color: var(--dim);
    font-size: 12px;
    flex: none;
  }
  .hc-reason {
    font-size: 15px;
    line-height: 1.5;
    color: var(--text);
    margin: 2px 0 0;
    overflow-wrap: anywhere;
  }
  .hc-note {
    font-size: 12.5px;
    line-height: 1.5;
    color: var(--dim);
    margin: 0;
  }
  .hc-live {
    font-size: 12.5px;
    line-height: 1.5;
    color: var(--muted);
    margin: 0;
  }
  .hc-desc {
    font-size: 12.5px;
    color: var(--muted);
    line-height: 1.5;
    margin: 0;
  }
  .hc-acts {
    display: flex;
    gap: 8px;
    flex-wrap: wrap;
    margin-top: 4px;
  }
</style>
