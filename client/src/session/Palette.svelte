<script lang="ts">
  import { tick, untrack } from 'svelte';

  import Icon from '../components/Icon.svelte';
  import DictateControl from '../composer/DictateControl.svelte';
  import TakeCard from '../composer/TakeCard.svelte';
  import { joined } from '../composer/view';
  import { echoes } from '../chat/echoes.svelte';
  import { subjectKey } from '../protocol';
  import { goTo, parseRoute } from '../routes';
  import { report, type Connection } from '../socket';
  import type { HomeWire } from '../wire/home';
  import { mintPromptId } from '../wire/ids';
  import type { SessionSlot } from '../wire/types';
  import type { PaletteVoice } from '../composer/palette-voice';
  import { closeSeat } from './close';
  import { paletteRows, type PaletteRow } from './view';

  /**
   * The command palette: Cmd+K's own surface, and the touch door to the same
   * things a keyboard reaches - the fleet, forge's commands and the doings.
   *
   * **One flat cursor over grouped rows.** The sections are headings; the
   * walk is by row, and it starts on the current project's orchestrator so
   * Cmd+K then Enter lands on it. Type to filter across every group, Enter
   * opens or runs, and Cmd+K again or Escape closes.
   */
  let {
    open,
    wire,
    slot,
    connection,
    sessionId,
    onclose,
    onpeek,
    voice,
  }: {
    open: boolean;
    wire: HomeWire;
    slot: SessionSlot;
    connection: Connection;
    /** The shown seat's occupant id, which the copy doing carries. */
    sessionId: string | null;
    onclose: () => void;
    /** Open the projects rail, over this page. Null while the rail is the
     *  column already - there would be nothing to peek at. */
    onpeek: (() => void) | null;
    /** The page's dictation voice, handed down by the composer; null where the
     *  page draws no composer (a test, or a seat with no box to answer from). */
    voice: PaletteVoice | null;
  } = $props();

  let needle = $state('');
  let cursor = $state(0);
  let field = $state<HTMLInputElement | null>(null);
  let panelEl = $state<HTMLElement | null>(null);

  const shown = $derived.by(() => {
    const q = needle.trim().toLowerCase();
    // A row that cannot act is not offered: the peek needs a rail to open
    // and the copy needs an occupant to copy, and a row that silently does
    // nothing reads as a broken control.
    const match = (row: PaletteRow) =>
      (onpeek !== null || row.doing !== 'peek') &&
      (sessionId !== null || row.doing !== 'copy') &&
      (q === '' || `${row.label} ${row.detail}`.toLowerCase().includes(q));
    return paletteRows(wire, slot)
      .map((section) => ({ title: section.title, rows: section.rows.filter(match) }))
      .filter((section) => section.rows.length > 0);
  });
  const flat = $derived(shown.flatMap((section) => section.rows));

  /**
   * The take the palette's row draws: only a take begun in this box, so a take
   * another box holds never draws its card here.
   */
  const takeCard = $derived(
    voice !== null && voice.active && voice.phase !== null
      ? {
          take: voice.take,
          phase: voice.phase,
          wire: voice.wire,
          silent: voice.silent,
          cancel: voice.cancel,
        }
      : null,
  );

  /**
   * Whether Escape cancels a live palette take rather than closing the
   * dialog: the take's card is drawn, or the capture is still opening.
   * The footer hint and the Escape guard read this one answer.
   */
  const takeLive = $derived(
    voice !== null && voice.active && (voice.dictate.opening || voice.phase !== null),
  );

  // Opening resets the walk and starts it on the orchestrator. The body is
  // untracked whole: it reads `flat` and writes state, and a registered read
  // would make every arriving home frame reset the cursor under the reader.
  $effect(() => {
    if (!open) return;
    untrack(() => {
      needle = '';
      const at = flat.findIndex((row) => row.orchestrator === true);
      cursor = at === -1 ? 0 : at;
      field?.focus();
    });
  });

  // The walk follows the eye: the walked row is kept in view as the arrows
  // move. jsdom carries no `scrollIntoView`, so the call is optional.
  $effect(() => {
    const row = flat[cursor];
    if (!open || row === undefined) return;
    document.getElementById(`pal-row-${row.id}`)?.scrollIntoView?.({ block: 'nearest' });
  });

  // The palette's landing target, registered while its voice is in hand: the
  // landing writes into the search query as every box joins its words, and puts
  // the caret back for the next key.
  $effect(() => {
    const held = voice;
    if (held === null) return;
    return held.register({
      set: (words: string) => {
        needle = joined(needle, words);
        void tick().then(() => {
          field?.focus();
        });
      },
      focus: () => field?.focus(),
    });
  });

  // The palette closing gives its box back: a live take it began is abandoned,
  // a submitted one still lands (in the composer's draft, because the palette is
  // shut), and the line goes with the box.
  $effect(() => {
    if (open) return;
    voice?.closed();
  });

  // **The search box takes the caret when the card leaves without a landing.**
  // A cancel from the card or a refused capture puts the input back in the
  // pin; the reader's next key should filter the list rather than land on the
  // page behind the scrim. Tab to the mic is unaffected: this runs when the
  // card's presence changes, not on unrelated focus moves.
  $effect(() => {
    if (!open) return;
    if (takeCard !== null) return;
    void tick().then(() => {
      field?.focus();
    });
  });

  // The open dialog owns Escape and Tab. Escape cancels an in-flight palette
  // take (opening, recording or transcribing - the composer's own Escape rule)
  // before it closes the palette; Tab cycles the dialog's own focusable
  // controls rather than walking out to the page behind the scrim.
  $effect(() => {
    if (!open) return;
    const onDown = (event: KeyboardEvent): void => {
      if (event.key === 'Escape') {
        // **The dialog owns Escape, its repeats included**: a held key must
        // not close the palette once the take it cancelled is already gone.
        event.preventDefault();
        event.stopPropagation();
        if (event.repeat) return;
        const held = voice;
        if (held !== null && takeLive) {
          held.cancel();
          return;
        }
        onclose();
        return;
      }
      if (event.key === 'Tab') {
        const list = tabbables();
        if (list.length === 0) return;
        event.preventDefault();
        const at = list.indexOf(document.activeElement as HTMLElement);
        const step = event.shiftKey ? -1 : 1;
        const next =
          at === -1
            ? event.shiftKey
              ? list.length - 1
              : 0
            : (at + step + list.length) % list.length;
        list[next]?.focus();
      }
    };
    window.addEventListener('keydown', onDown, true);
    return () => window.removeEventListener('keydown', onDown, true);
  });

  /** The dialog's own focusable controls: the input, the mic and a take's cancel. */
  function tabbables(): HTMLElement[] {
    if (panelEl === null) return [];
    return [...panelEl.querySelectorAll<HTMLElement>('input, button')].filter(
      (el) => el.tabIndex >= 0 && !el.hasAttribute('disabled'),
    );
  }

  function onkey(event: KeyboardEvent): void {
    if (event.key === 'ArrowDown') {
      event.preventDefault();
      cursor = Math.min(cursor + 1, flat.length - 1);
      return;
    }
    if (event.key === 'ArrowUp') {
      event.preventDefault();
      cursor = Math.max(cursor - 1, 0);
      return;
    }
    if (event.key === 'Enter') {
      event.preventDefault();
      const row = flat[cursor];
      if (row !== undefined) run(row);
      return;
    }
  }

  /** What a row does when it is opened: go, send, or a doing. */
  function run(row: PaletteRow): void {
    if (row.href !== undefined) {
      goTo(parseRoute(row.href));
      onclose();
      return;
    }
    if (row.text !== undefined) {
      // Exactly what the composer sends for a typed command, id included:
      // the CLI emits that prompt's lifecycle frames only under our uuid.
      const uuid = mintPromptId();
      // A command from the palette is this client's own send, so it carries
      // the column to the foot rather than counting in the badge.
      echoes.remember(subjectKey({ session: slot }), uuid);
      void connection.dispatch(
        {
          prompt_under: {
            key: slot,
            text: row.text,
            attachments: [],
            uuid,
            source: 'you',
          },
        },
        slot,
      );
      onclose();
      return;
    }
    if (row.doing === 'peek') {
      // The handler owns the whole move: it closes the palette AND turns the
      // palette's own history entry into the rail's, so one Back closes the
      // rail rather than a step landing under a step.
      if (onpeek === null) return;
      onpeek();
      return;
    }
    if (row.doing === 'copy') {
      const id = sessionId;
      if (id === null || typeof navigator === 'undefined') return;
      if (navigator.clipboard === undefined) {
        report('no clipboard on this page', row.label);
        onclose();
        return;
      }
      navigator.clipboard.writeText(id).then(
        () => onclose(),
        (why: unknown) => report('the clipboard refused the session id', why),
      );
      return;
    }
    if (row.doing === 'close') {
      closeSeat(connection, wire, slot, slot);
      onclose();
    }
  }
</script>

{#if open}
  <div class="pal" role="dialog" aria-modal="true" aria-label="seats and commands">
    <!-- The scrim is a click-catcher rather than a control: Escape and the
         input's own keys are the keyboard doors, so presentation is the
         honest role. -->
    <div class="pscrim" role="presentation" onclick={onclose}></div>
    <div class="panel" bind:this={panelEl}>
      <div class="pin" class:takeline={takeCard !== null} class:on={takeCard !== null}>
        <Icon name="search" class="dim" />
        {#if takeCard !== null}
          <TakeCard
            take={takeCard.take}
            wire={takeCard.wire}
            phase={takeCard.phase}
            silent={takeCard.silent}
            oncancel={takeCard.cancel}
            spread
          />
        {:else}
          <input
            bind:this={field}
            bind:value={needle}
            onkeydown={onkey}
            type="text"
            data-editor="palette"
            oninput={() => voice?.dismiss()}
            placeholder="go to a seat, run a command, or do a thing"
            role="combobox"
            aria-expanded="true"
            aria-controls="pal-rows"
            aria-activedescendant={flat[cursor] === undefined
              ? undefined
              : `pal-row-${flat[cursor]?.id}`}
            autocomplete="off"
            spellcheck="false"
            aria-label="seats and commands"
          />
        {/if}
        {#if voice !== null && voice.offered}
          <DictateControl dictate={voice.dictate} onpress={() => voice.press()} holdable={false} />
        {/if}
        <span class="esc">Esc</span>
      </div>
      {#if voice !== null && voice.line !== null}
        <div class="pal-line {voice.line.tone}" role="status">{voice.line.text}</div>
      {/if}
      <div class="rows" id="pal-rows" role="listbox" aria-label="seats and commands">
        {#if flat.length === 0}
          <div class="none">nothing matches</div>
        {:else}
          {#each shown as section (section.title)}
            <div class="grp">{section.title}</div>
            {#each section.rows as row (row.id)}
              {@const at = flat.indexOf(row)}
              <button
                type="button"
                class="it"
                class:sel={at === cursor}
                id={`pal-row-${row.id}`}
                role="option"
                tabindex={-1}
                aria-selected={at === cursor}
                onclick={() => run(row)}
                onmousemove={() => (cursor = at)}
              >
                {#if row.kind === 'seat'}
                  <span class="dot {row.mark ?? 'idle'}"></span>
                {:else}
                  <!-- One mark for both running something and doing
                       something: the label carries its own slash. -->
                  <span class="gl">{'\u{203a}'}</span>
                {/if}
                <span class="nm"
                  >{row.label}{#if row.orchestrator}<span class="kbd">current</span>{/if}</span
                >
                <span class="what">{row.detail}</span>
              </button>
            {/each}
          {/each}
        {/if}
      </div>
      <div class="pfoot">
        <span>{'\u{2191}\u{2193}'} move</span><span>{'\u{21a9}'} open</span>
        <span>{takeLive ? 'Esc cancels the take' : 'Cmd+K or Esc closes'}</span>
      </div>
    </div>
  </div>
{/if}
