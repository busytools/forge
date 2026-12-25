<script module lang="ts">
  /** How many pickers this page has mounted, for history-entry marks. */
  let pickers = 0;
</script>

<script lang="ts">
  /**
   * One choice from a list, drawn by the page rather than by the platform.
   *
   * **A native `<select>` is the control this replaces.** Its chooser is the
   * OS's own - unstyleable, and on Android its arrow sits tight against the
   * text - so the trigger here is the page's button with the house chevron,
   * and the list is a bottom sheet the page draws (issue #2968).
   *
   * **The sheet is an overlay like every other**: it takes a history entry so
   * the hardware Back closes it, it closes on Escape, it keeps Tab inside
   * itself, and the keyboard goes back to the trigger when it closes.
   *
   * It reads the theme's tokens only, so the next page that needs a choice
   * takes this component rather than copying it (rule 21).
   */
  import { onDestroy } from 'svelte';

  import Chevron from './Chevron.svelte';
  import Icon from './Icon.svelte';
  import type { PickOption } from './picker';
  import { withoutPromptState } from '../platform/prompt-state';

  let {
    label,
    options,
    value,
    onchange,
    title = 'choose one',
    disabled = false,
    variant = 'field',
    shown = undefined,
    pressed = false,
  }: {
    /** The visible label beside the field trigger; the trigger's name adds the seat.
     *  On a compact trigger (`inline` or `pill`) it is the trigger's whole name. */
    label: string;
    options: PickOption[];
    value: string | null;
    onchange: (next: string) => void;
    /** The sheet's heading. */
    title?: string;
    /** Whether the choice is frozen - an upload or a take already under way. */
    disabled?: boolean;
    /** The boxed field Share draws, or the board's compact inline/pill triggers. */
    variant?: 'field' | 'inline' | 'pill';
    /** What a compact trigger says when no option matches its value (the snooze state words). */
    shown?: string;
    /** Whether a pill trigger draws pressed (the card is snoozed). */
    pressed?: boolean;
  } = $props();

  /** This instance's history-entry mark, so two pickers cannot close each other. */
  const entry = `forgePicker${String(pickers++)}`;

  let open = $state(false);
  /**
   * Whether a close's pop is in flight. **A second close press is not another
   * pop**: the entry is already on its way out, and a second back would
   * traverse past the share page with the payload gone.
   */
  let closing = $state(false);
  let trigger = $state<HTMLButtonElement | null>(null);
  let sheet = $state<HTMLElement | null>(null);

  const current = $derived(options.find((option) => option.value === value) ?? null);
  /** What the field trigger says it is: the field's label and the seat it holds. */
  const name = $derived(variant === 'field' ? `${label}: ${current?.label ?? 'none'}` : label);
  /** What the trigger shows: the field's seat, or the compact trigger's mapped word,
   *  matched option label, or raw value, as the retired board picker showed. */
  const face = $derived(
    variant === 'field' ? (current?.label ?? 'none') : (shown ?? current?.label ?? value ?? 'none'),
  );

  /** Move the overlay under document.body: a host running a transform
   *  animation would otherwise become the containing block for the fixed
   *  veil and sheet, confining them to the host until the animation ends. */
  function overlayLayer(node: HTMLElement): { destroy(): void } {
    document.body.appendChild(node);
    return {
      destroy(): void {
        node.remove();
      },
    };
  }

  /** The current entry's state, as an object this component can read. */
  function heldState(): Record<string, unknown> {
    const held: unknown = history.state;
    return typeof held === 'object' && held !== null ? (held as Record<string, unknown>) : {};
  }

  function openSheet(): void {
    if (disabled || open || closing) return;
    history.pushState({ ...withoutPromptState(heldState()), [entry]: true }, '', location.href);
    open = true;
  }

  /** Close through the entry when it is on top, so Back and this are one path. */
  function close(): void {
    if (!open || closing) return;
    if (heldState()[entry] === true) {
      closing = true;
      history.back();
      return;
    }
    closed();
  }

  /** The close itself: no history, the state and the keyboard. */
  function closed(): void {
    closing = false;
    open = false;
    trigger?.focus();
  }

  function choose(next: string): void {
    onchange(next);
    close();
  }

  // **A remount strands nothing.** A second share replaces the page under an
  // open sheet; this component's popstate listener goes with it, and the entry
  // it took would swallow the next Back. Pop that entry on the way out.
  onDestroy(() => {
    // **A close already in flight owns the pop.** The entry still reads as
    // current until the queued pop lands, so a second back here would
    // traverse past the share page.
    if (!open || closing) return;
    if (heldState()[entry] === true) {
      history.back();
      return;
    }
    // **Buried under a route push, the entry cannot be popped now** without
    // stepping off the page above it. Drop it on the pop that lands on it
    // instead - the same one-step-behind close the session rail uses - so a
    // dead picker entry never eats a Back. **The listener stays until that
    // pop**: one that landed elsewhere has not reached the entry yet.
    const drop = (): void => {
      if (heldState()[entry] !== true) return;
      removeEventListener('popstate', drop);
      history.back();
    };
    addEventListener('popstate', drop);
  });

  // The hardware Back, and every other move through history, lands here.
  $effect(() => {
    const restore = (): void => {
      if (open) closed();
    };
    addEventListener('popstate', restore);
    return () => removeEventListener('popstate', restore);
  });

  // **The keyboard starts on the answer already given**, or on the first row
  // when nothing is picked, so a reader can press Enter twice without
  // hunting. **An empty roster still puts the keyboard in the sheet itself**,
  // rather than leaving it on the trigger behind the veil. Read through
  // `sheet`, so the run that first sees the bound element is the one that
  // places the keyboard.
  $effect(() => {
    if (!open || sheet === null) return;
    const marked = sheet.querySelector<HTMLElement>('.pickopt[aria-current="true"]');
    const first = sheet.querySelector<HTMLElement>('.pickopt');
    (marked ?? first ?? sheet).focus();
  });

  // **The keys belong to the window, not the sheet.** Chrome focuses the
  // sheet's own container when the reader clicks its grab bar, and WebKit
  // drops focus to the body; from either place a listener on the sheet hears
  // nothing, Shift+Tab walks onto the trigger behind the veil, and Escape
  // closes nothing (a modal keeps its keys on the window the same way).
  $effect(() => {
    const onKey = (event: KeyboardEvent): void => {
      if (!open) return;
      if (event.key === 'Escape') {
        event.preventDefault();
        close();
        return;
      }
      if (event.key !== 'Tab' || sheet === null) return;
      const focusable = [
        ...sheet.querySelectorAll<HTMLElement>('button, [href], input, select, textarea'),
      ].filter((element) => !element.hasAttribute('disabled'));
      const first = focusable[0];
      const last = focusable[focusable.length - 1];
      if (first === undefined || last === undefined) return;
      const at = document.activeElement;
      // **Anything outside the sheet is out of bounds**, the container
      // included: a WebKit click on the grab bar drops focus to the body, and
      // the next Tab must come back in rather than walk the page behind the
      // veil. The container is also its first stop for Shift+Tab and its
      // last for Tab, so the dialog holds the keyboard either way.
      const outside = !(at instanceof Node) || !sheet.contains(at);
      const atStart = outside || at === sheet || at === first;
      const atEnd = outside || at === sheet || at === last;
      if (event.shiftKey && atStart) {
        event.preventDefault();
        last.focus();
      } else if (!event.shiftKey && atEnd) {
        event.preventDefault();
        first.focus();
      }
    };
    addEventListener('keydown', onKey);
    return () => removeEventListener('keydown', onKey);
  });
</script>

{#snippet triggerButton()}
  <button
    class="pick"
    class:inline={variant === 'inline'}
    class:pill={variant === 'pill'}
    class:on={variant === 'pill' && pressed}
    type="button"
    bind:this={trigger}
    {disabled}
    aria-haspopup="dialog"
    aria-expanded={open}
    aria-label={name}
    onclick={openSheet}
  >
    <span class="who">{face}</span>
    <Chevron />
  </button>
{/snippet}

{#if variant === 'field'}
  <div class="picker">
    <span class="lab">{label}</span>
    {@render triggerButton()}
  </div>
{:else}
  {@render triggerButton()}
{/if}

{#if open}
  <!-- **Not `.scrim`**: that class is the session rail's, and its global rule
       keeps it invisible and off the pointer until the rail opens. -->
  <div class="overlay" use:overlayLayer>
    <div class="veil" role="presentation" onclick={close}></div>
    <div
      class="sheet"
      role="dialog"
      aria-modal="true"
      aria-label={title}
      tabindex="-1"
      bind:this={sheet}
    >
      <div class="grab" aria-hidden="true"></div>
      <h2>{title}</h2>
      <!-- **The rows are the part that scrolls.** The sheet is bounded by the
           viewport, with the grab bar, the title and cancel pinned, so a roster
           longer than the screen keeps its way out and its heading instead of
           pushing them off the top (the dock's `.opts` is the same shape). -->
      <div class="opts">
        {#each options as option (option.value)}
          <button
            class="pickopt"
            class:current={option.value === value}
            type="button"
            aria-current={option.value === value ? 'true' : undefined}
            onclick={() => choose(option.value)}
          >
            <span class="who">{option.label}</span>
            {#if option.note !== undefined}<span class="note">{option.note}</span>{/if}
            {#if option.value === value}<Icon
                name="check"
                class="tick"
                label="the current choice"
              />{/if}
          </button>
        {/each}
      </div>
      <button class="cancel" type="button" onclick={close}>cancel</button>
    </div>
  </div>
{/if}

<style>
  .picker {
    display: flex;
    align-items: center;
    gap: 10px;
  }

  .lab {
    color: var(--dim);
    font-family: var(--mono);
    font-size: 12.5px;
    text-transform: uppercase;
    letter-spacing: 0.08em;
  }

  .pick {
    flex: 1;
    min-width: 0;
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 10px;
    min-height: 44px;
    padding: 0 14px 0 14px;
    border: 1px solid var(--ctl);
    border-radius: 9px;
    background: var(--s2);
    color: var(--text);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  .pick[disabled] {
    color: var(--dim);
    cursor: default;
  }

  .pick .who {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  /* The house chevron, turned to point down and never squeezed: the room the
     native select's arrow on Android did not have. **`opacity: 1` because the
     shared `.arw` is a disclosure arrow that starts hidden**, shown only under
     a `<details>` summary; without it this trigger draws no chevron at all. */
  .pick :global(.arw) {
    flex: none;
    opacity: 1;
    transform: rotate(90deg);
    color: var(--muted);
    margin-right: 6px;
  }

  /* **A compact trigger keeps the board's own shape**: the inline mono
     owner/epic trigger and the footer's 24px snooze pill, beside the boxed
     field Share uses. The readable sentence is the trigger's aria-label; no
     visible label is drawn. */
  /* The inline trigger sits in a flex row (the create line, or a card's last
     line) whose own label can be a long epic subject, so it shrinks and lets
     `.who` wrap rather than sizing to max-content. */
  .pick.inline {
    flex: 0 1 auto;
    min-width: 0;
    max-width: 100%;
    justify-content: flex-start;
    gap: 5px;
    min-height: 0;
    padding: 5px 7px;
    border: 0;
    border-radius: 8px;
    background: transparent;
    color: var(--dim);
    font-family: var(--mono);
    font-size: 12.5px;
  }

  .pick.pill {
    flex: none;
    justify-content: flex-start;
    gap: 5px;
    min-height: 24px;
    padding: 0 10px;
    border: 1px solid var(--line);
    border-radius: 999px;
    background: transparent;
    color: var(--dim);
    font-family: var(--mono);
    font-size: 12.5px;
    white-space: nowrap;
  }

  /* The retired board picker let a long epic name wrap inside its trigger. */
  .pick.inline .who {
    white-space: normal;
  }

  .pick.inline:hover,
  .pick.pill:hover,
  .pick.pill.on {
    background: var(--s3);
    color: var(--text);
  }

  .pick.inline:disabled,
  .pick.pill:disabled {
    color: var(--dim);
    cursor: default;
  }

  .pick.inline :global(.arw),
  .pick.pill :global(.arw) {
    flex: none;
    width: 12px;
    height: 12px;
    opacity: 1;
    transform: rotate(90deg);
    color: currentColor;
    margin-right: 0;
  }

  /* The board's own focus ring; the field variant keeps the global accent. */
  .pick.inline:focus-visible,
  .pick.pill:focus-visible {
    outline: 2px solid var(--blue);
    outline-offset: 2px;
  }

  @media (pointer: coarse) {
    .pick.inline,
    .pick.pill {
      min-height: 44px;
    }
  }

  .overlay {
    display: contents;
  }

  .veil {
    position: fixed;
    inset: 0;
    z-index: 30;
    /* The theme's own ground, not a palette value of its own (rule 21). */
    background: color-mix(in srgb, var(--bg) 62%, transparent);
  }

  /* The overlay renders under document.body (the overlayLayer action), so the
     sheet carries its own base type and the veil and sheet reset the cursor
     that rows and cancel do not own. */
  .veil,
  .sheet {
    cursor: default;
  }

  .sheet {
    position: fixed;
    left: 0;
    right: 0;
    bottom: 0;
    z-index: 31;
    display: flex;
    flex-direction: column;
    max-height: min(78dvh, 640px);
    font-family: var(--ui);
    font-size: var(--fs-base);
    background: var(--s2);
    border-top: 1px solid var(--ctl);
    border-radius: 18px 18px 0 0;
    padding: 10px 0 calc(16px + var(--safe-bottom));
    box-shadow: 0 -18px 50px rgba(0, 0, 0, 0.55);
  }

  .grab {
    flex: none;
    width: 42px;
    height: 4px;
    border-radius: 2px;
    background: var(--ctl);
    margin: 0 auto 10px;
  }

  .sheet h2 {
    flex: none;
    margin: 0;
    padding: 4px 18px 10px;
    font-size: 13px;
    font-weight: 500;
    color: var(--muted);
    font-family: var(--mono);
    letter-spacing: 0.06em;
    text-transform: uppercase;
  }

  .opts {
    flex: 0 1 auto;
    min-height: 0;
    display: flex;
    flex-direction: column;
    overflow-y: auto;
    overscroll-behavior: contain;
  }

  /* **Not `.opt`**: that class is the dock's, and its global rule would round
     every row and the current row's band with the dock's own radius. */
  .pickopt {
    display: flex;
    flex: none;
    align-items: center;
    gap: 12px;
    min-height: 48px;
    padding: 0 18px;
    border: 0;
    background: transparent;
    color: var(--text);
    font: inherit;
    text-align: left;
    cursor: pointer;
  }

  .pickopt.current {
    background: var(--sel);
  }

  .pickopt .who {
    flex: 1;
    min-width: 0;
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .pickopt .note {
    color: var(--dim);
    font-family: var(--mono);
    font-size: 11.5px;
  }

  .pickopt :global(.tick) {
    flex: none;
    color: var(--accent);
  }

  .cancel {
    flex: none;
    min-height: 44px;
    margin: 10px 18px 0;
    border: 1px solid var(--line);
    border-radius: 9px;
    background: transparent;
    color: var(--text);
    font: inherit;
    cursor: pointer;
  }
</style>
