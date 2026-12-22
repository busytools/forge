<script lang="ts">
  import type { HandoffKind } from './ask';

  let { kind }: { kind: HandoffKind } = $props();
</script>

<svg viewBox="0 0 16 16" aria-hidden="true" focusable="false">
  {#if kind === 'browser'}
    <rect x="2" y="3" width="12" height="10" rx="2" />
    <line x1="2" y1="6.5" x2="14" y2="6.5" />
  {:else if kind === 'terminal'}
    <rect x="2" y="3" width="12" height="10" rx="2" />
    <path d="M4.5 6.5 6.5 8 4.5 9.5" />
    <line x1="7.5" y1="9.5" x2="11" y2="9.5" />
  {:else}
    <path d="M4 2.5h5l3 3v8H4z" />
    <line x1="6" y1="8" x2="10" y2="8" />
    <line x1="6" y1="10.5" x2="10" y2="10.5" />
  {/if}
</svg>

<style>
  svg {
    width: 14px;
    height: 14px;
    stroke: currentColor;
    fill: none;
    stroke-width: 1.5;
    stroke-linecap: round;
    stroke-linejoin: round;
  }
</style>
