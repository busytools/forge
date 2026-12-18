<script lang="ts">
  /**
   * The browser takeover's bar: back to chat, the parked ask's words, Done,
   * Not now, and the note line for what the person wants to say.
   *
   * **Drawn by the composer, outside its own container** (`.surf` is a
   * `container-type`, which makes it the containing block for fixed children),
   * so the bar sits at the window's top above the page surface. **The ask
   * rides the bar** because its card is drawn in the chat behind the page: the
   * words are here whenever the answers are. The note line is the dock's own
   * words row - the same Field, TakeCard and mic - so dictation here is the
   * composer's, not a second implementation. **What the take is doing is the
   * bar's to say**: the composer's band and notice rows are behind the
   * picture while the takeover is up, so the open and a refusal draw above
   * this row.
   */
  import { onMount } from 'svelte';

  import Icon from '../components/Icon.svelte';
  import DictateControl from './DictateControl.svelte';
  import Field from './Field.svelte';
  import TakeCard from './TakeCard.svelte';
  import { isPaneChord } from '../browser/chords';
  import { tabRows } from '../browser/host';
  import { focusBar, focusPage, pageHoldsKeyboard } from '../browser/link';
  import { holdsControl, surface, takeControl } from '../browser/surface.svelte';
  import type { NavState } from '../browser/surface.svelte';
  import { platform } from '../platform';
  import type { Dictation, RowPhase } from './dictate.svelte';
  import type { Take } from './wire';

  let {
    title,
    reason = null,
    namedTab = null,
    notes = $bindable(''),
    take = null,
    phase = null,
    wire = null,
    silent = null,
    nav = { can_back: false, can_forward: false },
    onabandon = () => {},
    onpress = () => {},
    dictate = null,
    dictation = false,
    takeline = null,
    opening = false,
    field = () => {},
    ondismiss = () => {},
    ondone = null,
    onnotnow = null,
    onback,
    onnav = null,
    onfeedback = null,
    cansend = true,
    onretry = null,
  }: {
    title: string;
    /** The parked ask's own words; null when no ask rides this seat's page. */
    reason?: string | null;
    /**
     * The tab the parked ask named, when one rides this bar: the title above
     * already says `tab N`, so the shown row's own name is deduped against it
     * rather than printed twice.
     */
    namedTab?: number | null;
    notes?: string;
    take?: Take | null;
    /**
     * What the take row is doing, from `takePhase`: **the page's own take
     * counts, not only the record's**. The record's take is the socket's echo,
     * so a take whose
     * stream has not gone out yet - a socket still opening, or the round trip
     * of every press - has no record and would draw an empty field here while
     * the composer's own row already draws its card.
     */
    phase?: RowPhase | null;
    wire?: {
      frames: number;
      bytes: number;
      rate: number | null;
      dbfs: number[];
      elapsedMs: number;
    } | null;
    silent?: string | null;
    /** What the page's own history allows; the server pushes it as it moves. */
    nav?: NavState;
    onabandon?: () => void;
    /** The bar's mic was pressed, which the composer reads to clear the box a
     *  take would otherwise land in. */
    onpress?: () => void;
    /** The take the note line's shared mic drives, from the composer. */
    dictate?: Dictation | null;
    dictation?: boolean;
    /**
     * What became of a take this page started, when the line is the bar's to
     * say: the note row is this surface's words row, and the composer's
     * own notice row is behind the picture while the takeover is up, so a
     * refusal routed there would be invisible exactly when the mic was pressed.
     *
     * **The line is the seat's, not the row's**, and it draws here whichever
     * row's press left it: the takeover covers the row that would have shown
     * it, and a seat's last take did or did not open regardless of which of
     * its mics was pressed.
     */
    takeline?: { tone: string; text: string } | null;
    /**
     * Whether the open has outlasted `OPEN_DRAWN_MS` - the composer's own
     * `openingShown`: false for the first 180ms and never true for an open
     * that lands inside it, so a quick press flashes nothing.
     *
     * **Nothing else on this surface says the open is running.** The card
     * draws from this page's own take, which exists only once the capture has
     * opened; until then the row keeps its field and mic and changes in no
     * way, so the press reads as dead.
     */
    opening?: boolean;
    /** The note field, so the composer can put the keyboard in it. */
    field?: (el: HTMLElement | null) => void;
    /** The reader typed in the row, which dismisses the line above it the way
     *  the same typing dismisses the composer's own notice. */
    ondismiss?: () => void;
    /** The hand-off's answers; null once no ask is parked, leaving back-to-chat. */
    ondone?: ((text: string) => void) | null;
    onnotnow?: ((text: string) => void) | null;
    onback: () => void;
    /** The history arrows' click; their keys are the surface's own. */
    onnav?: ((direction: 'back' | 'forward') => void) | null;
    onfeedback?: ((text: string) => void) | null;
    /** Whether those words can be sent: only a page the ask names answers. */
    cansend?: boolean;
    /** Present while the surface failed: the door back to a live page. */
    onretry?: (() => void) | null;
  } = $props();

  /** The ask's words, or `null` when there are none: an empty reason draws no row. */
  const askWords = $derived(reason === null || reason.trim() === '' ? null : reason);
  let barEl = $state<HTMLDivElement | null>(null);

  /** The element that had the keyboard before the bar took it. */
  let restoreTo: HTMLElement | null = null;

  /** Whether the shell's key monitor is installed and claims the
   *  browser-reserved Command chords, so the history arrows may name them:
   *  false until the shell answers, and false when the ask is refused. */
  let shellChords = $state(false);

  /** Every stop Tab may take inside the bar; a disabled control is not one. */
  function stops(): HTMLElement[] {
    const bar = barEl;
    if (bar === null) return [];
    return [
      ...bar.querySelectorAll<HTMLElement>(
        'a[href], button, textarea, input, [tabindex]:not([tabindex="-1"])',
      ),
    ].filter((el) => !el.hasAttribute('disabled') && el.getAttribute('aria-hidden') !== 'true');
  }

  /**
   * **The bar owns the keyboard while it has it**, so Tab wraps at both ends
   * rather than walking into the chat the takeover is covering.
   */
  function trap(event: KeyboardEvent): void {
    if (event.key !== 'Tab') return;
    const list = stops();
    const first = list[0];
    const last = list[list.length - 1];
    if (first === undefined || last === undefined) return;
    const active = document.activeElement;
    if (event.shiftKey && (active === first || active === barEl)) {
      event.preventDefault();
      last.focus({ preventScroll: true });
    } else if (!event.shiftKey && active === last) {
      event.preventDefault();
      first.focus({ preventScroll: true });
    }
  }

  /**
   * **The bar and the page canvas are two panes with one keyboard between
   * them.** Handing it back needs a live page field to take it and a viewer
   * that holds control: a failed surface has no picture and a watcher drives
   * nothing, so both keep the keyboard in the bar rather than dropping the
   * focus on the body.
   */
  function handToPage(): void {
    if (!pagePaneUp() || !holdsControl()) return;
    const ask = focusPage();
    if (ask === null) return;
    void ask.catch((why: unknown) => console.warn('the keyboard did not go back', why));
    const active = document.activeElement;
    if (active instanceof HTMLElement && barEl?.contains(active) === true) active.blur();
  }

  function keys(event: KeyboardEvent): void {
    // **The chords exist only where the page pane does.** A failed surface has
    // no field to move the keyboard to, so the keys stay the app's there.
    if (pagePaneUp() && isPaneChord(event)) {
      event.preventDefault();
      event.stopPropagation();
      handToPage();
      return;
    }
    trap(event);
  }

  /** Whether the page canvas is a pane right now. **The live surface's hidden
   *  field is the page pane**; opening and failed surfaces have no field, so
   *  their bar is the only pane and neither the chords nor their hint exist. */
  function pagePaneUp(): boolean {
    return surface.phase === 'live';
  }

  /** Whether a modal dialog owns the keyboard right now. */
  function modalOpen(): boolean {
    return document.querySelector('[aria-modal="true"]') !== null;
  }

  onMount(() => {
    const bar = barEl;
    const had = document.activeElement;
    restoreTo = had instanceof HTMLElement && had !== document.body ? had : null;
    // **Capture, because the note field stops its own keys**: the Field's
    // handler ends the event before it bubbles to this bar, so a Tab pressed
    // in the last stop would leave the surface.
    bar?.addEventListener('keydown', keys, true);
    // **A focus inside the bar takes the keyboard from the page.** The page
    // canvas and the bar share this document on every client, so the focus
    // event is the whole move; the link's `pageHoldsKeyboard` door stays for
    // a host whose native layer holds the keys instead.
    const keepKeyboard = (): void => {
      surface.pageKeys = false;
      if (!pageHoldsKeyboard()) return;
      const ask = focusBar();
      if (ask !== null) {
        void ask.catch((why: unknown) => console.warn('the keyboard did not come in', why));
      }
    };
    bar?.addEventListener('focusin', keepKeyboard);
    const toBar = (): void => {
      bar?.focus({ preventScroll: true });
    };
    const toPage = (): void => {
      const active = document.activeElement;
      if (active instanceof HTMLElement && bar?.contains(active) === true) active.blur();
    };
    window.addEventListener('forge-bar-focus', toBar);
    window.addEventListener('forge-page-focus', toPage);
    // **The pane chord works from body focus too.** A controller whose focus
    // fell to the body has no bar keydown to hear; the window-level handler
    // claims the chord for the two panes, sending focus to the bar when it
    // is not already there. Watchers get no hint and no focus move.
    const onWindowKey = (event: KeyboardEvent): void => {
      if (surface.phase !== 'live' || !holdsControl() || !isPaneChord(event)) return;
      // **An open modal owns the keyboard**: a pane chord while the file
      // prompt is up must not move focus to the bar behind the dialog.
      if (modalOpen()) return;
      event.preventDefault();
      event.stopPropagation();
      const active = document.activeElement;
      if (active instanceof HTMLElement && bar?.contains(active) === true) {
        handToPage();
        return;
      }
      const ask = focusBar();
      if (ask !== null) {
        void ask.catch((why: unknown) => console.warn('the keyboard did not come in', why));
      }
    };
    window.addEventListener('keydown', onWindowKey);
    // **The takeover opens with the keyboard in the bar**, so a key cannot
    // land in the chat behind the page; a fine pointer's surface takes it to
    // the page field once it holds control.
    bar?.focus({ preventScroll: true });
    // **The shell's answer names the chords the arrows may advertise**: the
    // command is asked once and a refusal leaves them unnamed.
    void platform()
      .shellBrowserChords()
      .then((claimed) => {
        shellChords = claimed;
      })
      .catch(() => {
        shellChords = false;
      });
    // **Everything behind the bar is inert, and the bar is inside that page**:
    // the walk marks each sibling on the bar's own path, so the chat, rail
    // and composer stop being tabbable while the picture covers them. **The
    // picture itself is kept live**: on every client that paints its own
    // canvas the gestures and the keyboard field are in there, and inert
    // would make them unreachable.
    const gated: HTMLElement[] = [];
    let node: Element | null = bar;
    while (node !== null && node.parentElement !== null) {
      const parent = node.parentElement;
      for (const sibling of parent.children) {
        if (sibling === node || !(sibling instanceof HTMLElement)) continue;
        if (sibling.classList.contains('takeover')) continue;
        if (sibling.hasAttribute('inert')) continue;
        sibling.setAttribute('inert', '');
        gated.push(sibling);
      }
      node = parent;
    }
    return () => {
      bar?.removeEventListener('keydown', keys, true);
      bar?.removeEventListener('focusin', keepKeyboard);
      window.removeEventListener('forge-bar-focus', toBar);
      window.removeEventListener('forge-page-focus', toPage);
      window.removeEventListener('keydown', onWindowKey);
      for (const behind of gated) behind.removeAttribute('inert');
      // **Only focus this bar still holds goes back**: a person who clicked
      // elsewhere has chosen their own place. A detached bar leaves focus on
      // the body, which is the same hand letting go.
      const active = document.activeElement;
      if (active === document.body || (bar !== null && bar.contains(active))) {
        restoreTo?.focus({ preventScroll: true });
      }
      restoreTo = null;
    };
  });

  /**
   * **A failed page holds no keyboard, so the bar takes it.** The picture is
   * taken down with the failure and the failure sentence has no control of
   * its own, so the bar's answers are what the keyboard has left to act on.
   */
  function takeKeyboardOnFailure(): void {
    if (surface.phase !== 'failed') return;
    const bar = barEl;
    if (bar === null) return;
    // **An open modal owns the keyboard**: a failure under the file prompt
    // must not pull focus out of the dialog to the bar behind it.
    if (modalOpen()) return;
    const active = document.activeElement;
    if (active instanceof HTMLElement && bar.contains(active)) return;
    bar.focus({ preventScroll: true });
  }

  $effect(() => {
    takeKeyboardOnFailure();
  });

  // **A modal that closes frees the keyboard**: a failure that landed while
  // the file prompt was open settles on the bar the moment the dialog leaves,
  // rather than leaving focus on the body.
  onMount(() => {
    window.addEventListener('forge-file-prompt-closed', takeKeyboardOnFailure);
    return () => window.removeEventListener('forge-file-prompt-closed', takeKeyboardOnFailure);
  });

  // The page area starts under the bar; a row the bar grows by (a take's card)
  // would otherwise be drawn underneath the picture.
  $effect(() => {
    const bar = barEl;
    if (bar === null) return;
    const set = (): void => {
      surface.barHeight = bar.getBoundingClientRect().height || 38;
    };
    set();
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(set);
    observer?.observe(bar);
    return () => {
      observer?.disconnect();
      surface.barHeight = 38;
    };
  });

  function send(): void {
    // The click and the Enter agree: a line that cannot answer sends nothing.
    if (!cansend || opening) return;
    const text = notes.trim();
    if (text === '' || onfeedback === null) return;
    onfeedback(text);
  }

  /**
   * Whether this surface's gestures reach the page. **Exactly one viewer
   * holds the role**, and the server names whose; a surface that does not
   * hold it draws the page and sends nothing until the person takes it.
   */
  const holding = $derived(holdsControl());

  /** The viewed profile's tab and window rows, as the server last pushed
   *  them: the same rows the strip draws, so the owner is the session's name
   *  and not the wire object. */
  const tabs = $derived.by(() => {
    if (surface.tabs === null) return [];
    try {
      return tabRows(surface.tabs);
    } catch {
      // The strip reports the unreadable list; the label names the tab alone.
      return [];
    }
  });

  /** The row the surface is showing, when the pushed list carries it. */
  const shownRow = $derived.by(() => {
    if (surface.tab === null) return null;
    return tabs.find((row) => row.number === surface.tab) ?? null;
  });

  /**
   * **The bar names the one page it is showing, never a list**: the row's
   * own name and title, its owner where the title falls back to the name
   * (so a fallback reads `window 5 · owner`, never `window 5 · window 5`),
   * and the bare tab number while the list does not carry the row.
   *
   * **The ask's own tab is not named twice.** The bar's title already reads
   * `browser hand-off · tab N`, so when the shown row is that same session
   * tab its title follows the divider alone - `· the page's title`. A person
   * window the ask's page opened, or any other tab, keeps the row's name.
   */
  const pageLabel = $derived.by(() => {
    if (surface.tab === null) return null;
    const row = shownRow;
    if (row === null) return `tab ${surface.tab}`;
    if (namedTab !== null && surface.tab === namedTab && !row.person && !row.titleFallback) {
      return `· ${row.title}`;
    }
    return row.titleFallback ? `${row.name} · ${row.owner}` : `${row.name} · ${row.title}`;
  });
</script>

<div
  class="takeover-bar"
  role="region"
  aria-label="the browser takeover"
  aria-keyshortcuts={surface.pageKeys ? 'Meta+Alt+ArrowDown Meta+Alt+ArrowUp' : undefined}
  tabindex="-1"
  bind:this={barEl}
>
  <div class="tb-row">
    <button class="tb-btn d" type="button" onclick={onback}>back to chat</button>
    <span class="tb-nav" role="group" aria-label="the page's history">
      <button
        class="tb-btn nav"
        type="button"
        aria-label="back"
        title={shellChords ? 'back (Cmd+[)' : 'back'}
        disabled={!holding || !nav.can_back}
        onclick={() => onnav?.('back')}
      >
        <Icon name="back" />
      </button>
      <button
        class="tb-btn nav"
        type="button"
        aria-label="forward"
        title={shellChords ? 'forward (Cmd+])' : 'forward'}
        disabled={!holding || !nav.can_forward}
        onclick={() => onnav?.('forward')}
      >
        <Icon name="forward" />
      </button>
    </span>
    <span class="tb-title">{title}</span>
    {#if surface.pageKeys}
      <!-- **The keyboard is in the page and this bar is one chord away.** A
           keyboard-only reader who cannot see this has to conclude the bar is
           mouse-only, which is the defect the pane routing fixed. -->
      <span class="tb-hint"><kbd>Cmd</kbd> <kbd>Opt</kbd> <kbd>Down</kbd> to focus the bar</span>
    {/if}
    {#if pageLabel !== null}
      <!-- **The one page this bar shows, named from the pushed tab list**:
           one browser instance per slot, so there is no list to switch and a
           window the person opened follows the surface in. The visible text
           is the name, so the span carries none of its own. -->
      <span
        class="tb-title tb-shown"
        title={shownRow !== null && shownRow.url !== '' ? shownRow.url : undefined}
      >
        {pageLabel}
      </span>
    {/if}
    <span class="tb-acts">
      {#if surface.phase === 'live'}
        <button
          class="tb-btn"
          type="button"
          aria-pressed={holding}
          onclick={() => void takeControl(!holding)}
        >
          {holding ? 'release control' : 'take control'}
        </button>
      {/if}
      {#if onretry !== null}
        <button class="tb-btn" type="button" onclick={onretry}>try again</button>
      {/if}
      {#if ondone !== null && onnotnow !== null && phase === null && !opening}
        <button class="tb-btn" type="button" onclick={() => ondone?.(notes.trim())}>Done</button>
        {#if onfeedback !== null && notes.trim() !== ''}
          <button class="tb-btn d" type="button" onclick={send}>send feedback</button>
        {/if}
        <button class="tb-btn d" type="button" onclick={() => onnotnow?.(notes.trim())}>
          Not now
        </button>
      {/if}
    </span>
  </div>
  {#if askWords !== null}
    <!-- **The ask, on the bar that answers it.** The card carrying these
         words is drawn in the chat behind the browser surface, so with the
         takeover up this is the only place the person can read what is
         asked. -->
    <div class="tb-ask">{askWords}</div>
  {/if}
  {#if onfeedback !== null}
    {#if opening}
      <!-- The open, in the bar and only past the wait the props doc names:
           until this page's own take exists there is nothing else on the
           surface that says the press landed. -->
      <div class="tb-line opening">
        <span class="ring" aria-hidden="true"></span>opening the microphone…
      </div>
    {:else if takeline !== null}
      <!-- The reason a take pressed here did not open, in the bar: the
           composer's own row is behind the picture, so a line drawn there is
           a press that looks dead. -->
      <div class="tb-line {takeline.tone}">{takeline.text}</div>
    {/if}
    <div class="tb-feedback">
      {#if phase !== null}
        <TakeCard {take} {phase} {wire} oncancel={onabandon} {silent} spread />
      {:else}
        <Field
          editor="bar"
          class="tb-field"
          bind:value={notes}
          {field}
          rows={1}
          placeholder="an optional note for the agent"
          oninput={() => ondismiss()}
          onkeydown={(event: KeyboardEvent) => {
            event.stopPropagation();
            if (event.key === 'Enter') send();
          }}
        />
      {/if}
      {#if dictation && dictate !== null}
        <DictateControl {dictate} {onpress} holdable={false} />
      {/if}
      {#if cansend && phase === null && !opening && notes.trim() !== ''}
        <button class="sendb" type="button" aria-label="send feedback" onclick={send}>
          <Icon name="send" />
        </button>
      {/if}
    </div>
  {/if}
</div>
