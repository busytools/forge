<script lang="ts">
  import type { Snippet } from 'svelte';

  import type { Dictation, RowPhase } from '../composer/dictate.svelte';
  import type { Take } from '../composer/wire';
  import DictateControl from '../composer/DictateControl.svelte';
  import Field from '../composer/Field.svelte';
  import TakeCard from '../composer/TakeCard.svelte';
  import type { HandoffLine } from './ask';

  let {
    reason,
    notes = $bindable(''),
    field = undefined,
    placeholder = 'an optional note for the agent',
    rows = 1,
    ariaLabel = undefined,
    dictate = null,
    dictation = false,
    take = null,
    phase = null,
    wire = null,
    silent = null,
    opening = false,
    line = null,
    hint = null,
    hintWarn = false,
    answers = true,
    primaryLabel = 'Done',
    primaryDisabled = false,
    onprimary,
    feedbackLabel = 'send feedback',
    feedbackDisabled = false,
    onfeedback = null,
    showFeedback = 'with-words',
    notNowLabel = 'Not now',
    notNowDisabled = false,
    onnotnow = null,
    onpress = () => {},
    onhold = () => {},
    holdable = true,
    panel = undefined,
    onabandon = () => {},
    ondismiss = () => {},
    onenter = null,
    element = undefined,
  }: {
    reason: string | null;
    notes?: string;
    field?: (el: HTMLElement | null) => void;
    placeholder?: string;
    rows?: number;
    ariaLabel?: string;
    dictate?: Dictation | null;
    dictation?: boolean;
    take?: Take | null;
    phase?: RowPhase | null;
    wire?: {
      frames: number;
      bytes: number;
      rate: number | null;
      dbfs: number[];
      elapsedMs: number;
    } | null;
    silent?: string | null;
    opening?: boolean;
    line?: HandoffLine | null;
    hint?: string | null;
    hintWarn?: boolean;
    answers?: boolean;
    primaryLabel?: string;
    primaryDisabled?: boolean;
    onprimary: (text: string) => void;
    feedbackLabel?: string;
    feedbackDisabled?: boolean;
    onfeedback?: ((text: string) => void) | null;
    showFeedback?: 'with-words' | 'always';
    notNowLabel?: string;
    notNowDisabled?: boolean;
    onnotnow?: ((text: string) => void) | null;
    onpress?: () => void;
    onhold?: () => void;
    holdable?: boolean;
    panel?: Snippet;
    onabandon?: () => void;
    ondismiss?: () => void;
    onenter?: (() => void) | null;
    element?: (el: HTMLDivElement | null) => void;
  } = $props();

  const words = $derived(notes.trim() !== '');
  const fieldHandle = $derived(field ?? ((): void => {}));
  let askEl = $state<HTMLDivElement | null>(null);

  $effect(() => {
    element?.(askEl);
    return () => {
      element?.(null);
    };
  });
</script>

<div class="hf-ask" bind:this={askEl}>
  {#if reason !== null && reason.trim() !== ''}
    <div class="hf-reason"><span class="tag">ask</span><span>{reason}</span></div>
  {/if}
  {#if opening}
    <div class="hf-line muted">
      <span class="hf-ring" aria-hidden="true"></span>opening the microphone...
    </div>
  {:else if line !== null}
    <div class="hf-line {line.tone}">{line.text}</div>
  {/if}
  <div class="hf-row">
    {#if phase !== null}
      <TakeCard {take} {wire} {phase} oncancel={onabandon} spread {silent} />
    {:else}
      <Field
        editor="bar"
        class="hf-field"
        bind:value={notes}
        field={fieldHandle}
        {rows}
        {placeholder}
        aria={ariaLabel === undefined ? {} : { label: ariaLabel }}
        oninput={ondismiss}
        onkeydown={(event: KeyboardEvent) => {
          event.stopPropagation();
          if (event.key === 'Enter' && onenter !== null && rows === 1) {
            event.preventDefault();
            onenter();
          }
        }}
      />
    {/if}
    {#if dictation && dictate !== null}
      <DictateControl {dictate} {onpress} {onhold} {holdable} />
    {/if}
    {#if answers}
      <span class="hf-acts-row">
        <button
          class="hf-btn p"
          type="button"
          disabled={primaryDisabled}
          onclick={() => onprimary(notes.trim())}>{primaryLabel}</button
        >
        {#if onfeedback !== null && (showFeedback === 'always' || words)}
          <button
            class="hf-btn"
            type="button"
            disabled={feedbackDisabled}
            onclick={() => onfeedback(notes.trim())}>{feedbackLabel}</button
          >
        {/if}
        {#if onnotnow !== null}
          <button
            class="hf-btn d"
            type="button"
            disabled={notNowDisabled}
            onclick={() => onnotnow(notes.trim())}>{notNowLabel}</button
          >
        {/if}
      </span>
    {/if}
  </div>
  {#if hint !== null}<p class="hf-hint" class:warn={hintWarn}>{hint}</p>{/if}
  {#if panel !== undefined}{@render panel()}{/if}
</div>
