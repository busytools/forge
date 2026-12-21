<script lang="ts">
  import { tick, type Snippet } from 'svelte';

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
    ariaLabel = 'an optional note for the agent',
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
    notNowDisabled = false,
    onnotnow = null,
    onpress = () => {},
    onhold = () => {},
    holdable = true,
    panel = undefined,
    onabandon = () => {},
    ondismiss = () => {},
    onenter = null,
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
    notNowDisabled?: boolean;
    onnotnow?: ((text: string) => void) | null;
    onpress?: () => void;
    onhold?: () => void;
    holdable?: boolean;
    panel?: Snippet;
    onabandon?: () => void;
    ondismiss?: () => void;
    onenter?: (() => void) | null;
  } = $props();

  const words = $derived(notes.trim() !== '');
  let askEl = $state<HTMLDivElement | null>(null);
  let actsEl = $state<HTMLSpanElement | null>(null);
  let noteEl = $state<HTMLElement | null>(null);
  const fieldHandle = $derived.by(() => {
    const forward = field;
    return (el: HTMLElement | null) => {
      noteEl = el;
      forward?.(el);
    };
  });

  /**
   * **A closing or disabling action row does not drop the keyboard to the
   * page.** The row unmounts when the answers go (an answer crossing, a take,
   * a slow open), and its buttons disable in place while one crosses; either
   * way a focused control that is about to go moves focus to the note field,
   * or to the deck root while a take owns the row, before the platform can
   * blur it to the body.
   */
  $effect.pre(() => {
    const rowAnswers = answers;
    const rowPhase = phase;
    const primaryGone = primaryDisabled;
    const feedbackGone =
      feedbackDisabled || onfeedback === null || (showFeedback !== 'always' && !words);
    const notNowGone = notNowDisabled || onnotnow === null;
    const active = document.activeElement;
    if (!(active instanceof HTMLElement) || actsEl?.contains(active) !== true) return;
    const act = active.dataset.act ?? '';
    const doomed =
      !rowAnswers ||
      (act === 'primary' && primaryGone) ||
      (act === 'feedback' && feedbackGone) ||
      (act === 'notnow' && notNowGone);
    if (doomed) {
      const target = rowPhase === null ? (noteEl ?? askEl) : askEl;
      target?.focus({ preventScroll: true });
    }
  });

  /**
   * **A take card replacing the focused field keeps the keyboard in the
   * deck.** The field unmounts with focus inside it; the take card's cancel
   * door, or the deck root while the card is mounting, takes it instead of
   * letting it fall to the page body.
   */
  let shownPhase: RowPhase | null = null;
  $effect.pre(() => {
    const rowPhase = phase;
    const active = document.activeElement;
    if (shownPhase === null && rowPhase !== null && noteEl !== null && active === noteEl) {
      askEl?.focus({ preventScroll: true });
      void tick().then(() => {
        const cancel =
          askEl?.querySelector<HTMLButtonElement>('[aria-label="abandon the take"]') ?? null;
        if (document.activeElement === askEl || document.activeElement === document.body) {
          (cancel ?? askEl)?.focus({ preventScroll: true });
        }
      });
    }
    shownPhase = rowPhase;
  });

  /**
   * **The field gets the keyboard back when the card leaves.** Cancelling a
   * take unmounts the focused cancel door and remounts the field; when that
   * leaves nothing holding focus (the body), the field takes it.
   */
  let settledPhase: RowPhase | null = null;
  $effect(() => {
    const rowPhase = phase;
    if (settledPhase !== null && rowPhase === null) {
      void tick().then(() => {
        const active = document.activeElement;
        if (active === document.body || active === null || active === askEl) {
          (noteEl ?? askEl)?.focus({ preventScroll: true });
        }
      });
    }
    settledPhase = rowPhase;
  });
</script>

<div class="hf-ask" bind:this={askEl} tabindex="-1">
  {#if reason !== null && reason.trim() !== ''}
    <div class="hf-reason"><span class="tag">ask</span><span>{reason}</span></div>
  {/if}
  {#if line !== null}
    <div class="hf-line {line.tone}">{line.text}</div>
  {:else if opening}
    <div class="hf-line muted">
      <span class="hf-ring" aria-hidden="true"></span>opening the microphone...
    </div>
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
        aria={{ label: ariaLabel }}
        oninput={ondismiss}
        onkeydown={(event: KeyboardEvent) => {
          event.stopPropagation();
          if (event.key === 'Enter' && onenter !== null && rows === 1) {
            event.preventDefault();
            if (answers) onenter();
          }
        }}
      />
    {/if}
    {#if dictation && dictate !== null}
      <DictateControl {dictate} {onpress} {onhold} {holdable} />
    {/if}
    {#if answers}
      <span class="hf-acts-row" bind:this={actsEl}>
        <button
          class="hf-btn p"
          type="button"
          data-act="primary"
          disabled={primaryDisabled}
          onclick={() => onprimary(notes.trim())}>{primaryLabel}</button
        >
        {#if onfeedback !== null && (showFeedback === 'always' || words)}
          <button
            class="hf-btn"
            type="button"
            data-act="feedback"
            disabled={feedbackDisabled}
            onclick={() => onfeedback(notes.trim())}>{feedbackLabel}</button
          >
        {/if}
        {#if onnotnow !== null}
          <button
            class="hf-btn d"
            type="button"
            data-act="notnow"
            disabled={notNowDisabled}
            onclick={() => onnotnow(notes.trim())}>Not now</button
          >
        {/if}
      </span>
    {/if}
  </div>
  {#if hint !== null}<p class="hf-hint" class:warn={hintWarn}>{hint}</p>{/if}
  {#if panel !== undefined}{@render panel()}{/if}
</div>
