<script lang="ts">
  import DictateControl from './DictateControl.svelte';
  import type { Dictation, RowPhase } from './dictate.svelte';
  import Field from './Field.svelte';
  import TakeCard from './TakeCard.svelte';
  import type { Take } from './wire';

  /**
   * The send-back line a held card opens when the reader wants to hand it to
   * the agent with words. Slack's draft and the vault's held call share it:
   * the shape is one row of words, the mic that dictates into them, the take's
   * card in their place while one runs, and the button that sends them.
   *
   * The take's card draws where the words will land, so a reader who pressed
   * the send-back mic sees their recording where the words are going.
   *
   * **The mic stays beside the card.** A take started from this box is
   * finished by the control that started it, so the card is not the whole row
   * here either - the same rule the share sheet follows (issue #2968).
   *
   * The row names the send-back editor (`feedback`) for both callers - the
   * held post's field always did, and the vault note now uses the same name so
   * the composer's destination and the keyboard's editor table read both notes
   * the same way. `phase` is the page's own take phase for this row's box,
   * which swaps the field for the card and turns the row live from the press
   * rather than waiting for a record frame to draw the take.
   *
   * **The verb stands down while a card holds the row**: the field's value is
   * hidden behind the card then, so sending it would answer with text the
   * reader cannot see, and the words the card is taking have not landed yet.
   */
  let {
    value = $bindable(),
    placeholder = 'What should change?',
    label,
    disabled = false,
    phase = null,
    dictation = false,
    dictate = null,
    take = null,
    wire = null,
    silent = null,
    onmic = () => {},
    onabandon = () => {},
    onkeydown,
    field,
    onsend,
  }: {
    value: string;
    placeholder?: string;
    label: string;
    /** Whether the card's own state already has an answer in flight, which
     *  draws the verb unavailable rather than letting a press do nothing. */
    disabled?: boolean;
    /** What the running take in this row is doing, or `null` when the take
     *  belongs elsewhere: the card takes the field's place and the row goes
     *  live while it is set, from the press's opening through the take. */
    phase?: RowPhase | null;
    /** Whether this install can dictate at all, which gates the mic. */
    dictation?: boolean;
    /** The dictation control this box wears, owned by the page's take. */
    dictate?: Dictation | null;
    /** The record's take, once the server has one. */
    take?: Take | null;
    /** The counts the page produced for its own take. */
    wire?: {
      frames: number;
      bytes: number;
      rate: number | null;
      dbfs: number[];
      elapsedMs: number;
    } | null;
    /** What the row says when the device is feeding the capture nothing. */
    silent?: string | null;
    /** The reader pressed this box's mic: the next take belongs here. */
    onmic?: () => void;
    /** Abandon the running take, from the card's own way out. */
    onabandon?: () => void;
    onkeydown: (event: KeyboardEvent) => void;
    field: (el: HTMLElement | null) => void;
    onsend: () => void;
  } = $props();
</script>

<div class="sendback" class:on={phase !== null}>
  {#if phase !== null}
    <TakeCard {take} {wire} {phase} oncancel={onabandon} {silent} spread />
  {:else}
    <Field
      editor="feedback"
      class="notes"
      bind:value
      rows={2}
      {placeholder}
      aria={{ label }}
      {onkeydown}
      {field}
    />
  {/if}
  {#if dictation && dictate !== null}
    <DictateControl {dictate} onpress={onmic} />
  {/if}
  <button class="btn" disabled={disabled || phase !== null || value.trim() === ''} onclick={onsend}
    >Send back</button
  >
</div>
