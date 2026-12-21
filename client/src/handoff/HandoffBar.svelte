<script lang="ts">
  import type { Snippet } from 'svelte';

  import KindMark from './KindMark.svelte';
  import type { HandoffKind, HandoffTone } from './ask';

  let {
    kind,
    title,
    subtitle = null,
    subtitleTitle = null,
    state: stateWord = null,
    stateClass = '',
    onback,
    backLabel = 'back to chat',
    controls,
    element = undefined,
    ariaLabel = undefined,
    ariaKeyshortcuts = undefined,
  }: {
    kind: HandoffKind;
    title: string;
    subtitle?: string | null;
    /** The address the subtitle names, shown on hover when the surface has one. */
    subtitleTitle?: string | null;
    state?: { text: string; tone?: HandoffTone } | null;
    /** Extra class on the state word (the terminal keeps its fixed slot: tn-state). */
    stateClass?: string;
    onback: () => void;
    backLabel?: string;
    controls: Snippet;
    element?: (el: HTMLDivElement | null) => void;
    ariaLabel?: string;
    ariaKeyshortcuts?: string;
  } = $props();

  let barEl = $state<HTMLDivElement | null>(null);

  $effect(() => {
    element?.(barEl);
    return () => {
      element?.(null);
    };
  });
</script>

<!-- svelte-ignore a11y_no_noninteractive_tabindex -->
<div
  class="hf-bar"
  bind:this={barEl}
  role={ariaLabel === undefined ? undefined : 'region'}
  aria-label={ariaLabel}
  aria-keyshortcuts={ariaKeyshortcuts}
  tabindex={ariaLabel === undefined ? undefined : -1}
>
  <button class="hf-btn d" type="button" onclick={onback}>{backLabel}</button>
  <span class="hf-kind" aria-hidden="true"><KindMark {kind} /></span>
  <span class="hf-title">{title}</span>
  {#if subtitle !== null && subtitle !== ''}<span
      class="hf-sub"
      title={subtitleTitle ?? undefined}>{subtitle}</span
    >{/if}
  {#if stateWord !== null}<span
      class="hf-state {stateWord.tone ?? 'muted'} {stateClass}"
      role="status">{stateWord.text}</span
    >{/if}
  <span class="hf-acts">{@render controls()}</span>
</div>
