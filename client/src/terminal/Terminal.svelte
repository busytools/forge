<script lang="ts">
  import { onMount, tick } from 'svelte';
  import { Terminal as Xterm } from '@xterm/xterm';
  import { FitAddon } from '@xterm/addon-fit';
  import { Unicode11Addon } from '@xterm/addon-unicode11';
  import { SearchAddon } from '@xterm/addon-search';
  import '@xterm/xterm/css/xterm.css';

  import { withoutPromptState } from '../platform/prompt-state';
  import HandoffAsk from '../handoff/HandoffAsk.svelte';
  import HandoffBar from '../handoff/HandoffBar.svelte';
  import { handoffTitle, type HandoffLine, type HandoffTone } from '../handoff/ask';
  import { boxKey } from '../composer/box.svelte';
  import { axesFor, deviceFor, rememberAxes, rememberDevice } from '../composer/dictation';
  import {
    abandonOnDestroy,
    Dictation,
    OPEN_DRAWN_MS,
    openCapture,
    takeCounts,
    takePhase,
    takeSilenceLine,
    type TakeLine,
  } from '../composer/dictate.svelte';
  import DictationPanel from '../composer/DictationPanel.svelte';
  import { Landing } from '../composer/landing';
  import { joined } from '../composer/view';
  import { composerFrom } from '../composer/wire';
  import { watchSession, type SessionRead } from '../session/live';
  import { DEFAULT_AXES, type DictateAxes } from '../session/wire';
  import type { Connection } from '../socket';
  import type { SessionSlot } from '../wire/types';
  import { terminalRecord } from './record.svelte';
  import { terminalLink } from './link';
  import {
    attachSurface,
    closeTerminal,
    controlTerminal,
    controlling,
    handOff,
    mayType,
    onOutput,
    onScreen,
    reconcileSurfaceSize,
    surface,
    terminalStateLine,
    type TerminalPhase,
  } from './surface.svelte';

  /**
   * The raised terminal: a full-window layer under the shared hand-off bar,
   * the browser takeover's sibling.
   *
   * **xterm.js draws; the server owns the screen.** The attach's `terminal_view`
   * is a VT repaint, the output frames are the shell's own bytes, and the
   * keystrokes go back as bytes. Nothing here interprets a command.
   */
  let {
    connection,
    seat,
    dictation = false,
  }: {
    connection: Connection;
    seat: SessionSlot;
    dictation?: boolean;
  } = $props();

  let host = $state<HTMLElement | null>(null);
  let term: Xterm | null = null;
  let phase = $state<TerminalPhase>('opening');
  let reason = $state<string | null>(null);
  /** The seat's terminal as its record carries it, which the update keeps fresh. */
  const summary = $derived(terminalRecord.terminal);
  let mounted = true;
  /** Whether this mount pushed a page-history entry. */
  let pushed = false;

  function token(name: string, fallback: string): string {
    if (typeof window === 'undefined') return fallback;
    const value = getComputedStyle(document.documentElement).getPropertyValue(name).trim();
    return value === '' ? fallback : value;
  }

  /** The palette from the one token set; the hex values are its fallbacks for
   *  a token the theme does not set. */
  function palette() {
    return {
      background: token('--bg', '#04050a'),
      foreground: token('--text', '#c9d1d9'),
      cursor: token('--accent', '#f47600'),
      cursorAccent: token('--bg', '#04050a'),
      selectionBackground: token('--s3', '#1b2130'),
      black: token('--ansi-black', '#1b1f27'),
      red: token('--ansi-red', '#f47067'),
      green: token('--ansi-green', '#7ee787'),
      yellow: token('--ansi-yellow', '#d29922'),
      blue: token('--ansi-blue', '#6cb6ff'),
      magenta: token('--ansi-magenta', '#dcbdfb'),
      cyan: token('--ansi-cyan', '#39c5cf'),
      white: token('--ansi-white', '#b1bac4'),
      brightBlack: token('--ansi-bright-black', '#6e7681'),
      brightRed: token('--ansi-bright-red', '#ff938a'),
      brightGreen: token('--ansi-bright-green', '#aff5b4'),
      brightYellow: token('--ansi-bright-yellow', '#e3b341'),
      brightBlue: token('--ansi-bright-blue', '#79c0ff'),
      brightMagenta: token('--ansi-bright-magenta', '#f0b6ff'),
      brightCyan: token('--ansi-bright-cyan', '#56d4dd'),
      brightWhite: token('--ansi-bright-white', '#f0f6fc'),
    };
  }

  /** The state line: what the terminal is doing, in words and not only colour. */
  const stateLine = $derived(
    terminalStateLine({
      phase,
      reason,
      terminal: summary,
      viewer: surface.viewer,
      controller: surface.controller,
      controlReason: surface.control_reason,
    }),
  );

  /** The state word's tone, in the shared bar's vocabulary. */
  const stateTone = $derived.by((): HandoffTone => {
    if (phase === 'failed') return 'bad';
    if (controlling()) return 'accent';
    if (summary?.held === true) return 'warn';
    return 'muted';
  });

  /** The shell's own name and the directory, as the bar spells them. */
  const where = $derived.by((): string | null => {
    const held = summary;
    if (held === null) return null;
    return `${held.shell.split('/').pop() ?? 'shell'} · ${held.cwd}`;
  });

  /** The title the bar spells: the id, the shell and its cwd, once the attach names them. */
  const title = $derived.by((): string => {
    const name = surface.id === null ? 'terminal' : `terminal ${surface.id}`;
    return where === null ? name : `${name} · ${where}`;
  });

  /** The bar names a parked ask and keeps the shell and directory beneath it. */
  const barTitle = $derived.by((): string => {
    const parked = handOff.current;
    if (parked === null) return title;
    return handoffTitle(
      'terminal',
      parked.terminal === null ? null : `terminal ${parked.terminal}`,
    );
  });
  const barSubtitle = $derived(handOff.current === null ? null : where);

  /**
   * Whether this client may type: the controller, or the hand-off's door
   * while nobody has claimed it.
   */
  const typing = $derived(mayType());

  /**
   * The seat's own record, read as an observer: the take's phase and the
   * notice a landing arrives on are the record's, and this surface reads one
   * for exactly that - the words a take leaves reach the deck only through it.
   */
  let session = $state<SessionRead>({ wire: null, refused: null, review: false });
  $effect(() => {
    return watchSession(connection, seat, false).subscribe(($next) => {
      session = $next;
    });
  });
  const composer = $derived(composerFrom(session.wire?.composer));

  /** The line a take this surface could not start left behind, drawn in the
   *  deck's own line slot. */
  let dictateLine = $state<TakeLine | null>(null);
  const landing = new Landing('terminal');
  /** The deck's note, and what began the running take that is filling it. */
  let takeIn = $state<'notes' | null>(null);
  let notes = $state('');
  let pressedNotes = $state(false);
  let notesField = $state<HTMLElement | null>(null);

  /**
   * The axes and input this seat dictates with, held the way the composer's
   * page holds its own and written back to this machine's storage.
   */
  let axesEdit = $state<DictateAxes | null>(null);
  let deviceEdit = $state<string | null>(null);
  const seatKey = $derived(boxKey(seat));
  const defaults = $derived(connection.settings()?.dictate ?? DEFAULT_AXES);
  const axes = $derived(axesEdit ?? axesFor(seatKey, defaults));
  const device = $derived(deviceEdit ?? deviceFor(seatKey));

  function setAxes(next: DictateAxes): void {
    axesEdit = next;
    rememberAxes(seatKey, next);
  }

  function setDevice(next: string | null): void {
    deviceEdit = next;
    rememberDevice(seatKey, next);
  }

  /** The take the deck's mic drives, over the composer's own modules. */
  const dictate = new Dictation({
    connection: () => connection,
    seat: () => seat,
    surface: 'terminal',
    shown: () => composer.take !== null,
    options: () => axesFor(boxKey(seat), defaults),
    device: () => deviceFor(boxKey(seat)),
    capture: openCapture,
    onStart: () => {
      takeIn = 'notes';
      dictateLine = null;
      if (handOff.current !== null) handOff.current.line = null;
      landing.arm(boxKey(seat), composer.notice);
    },
    onDropped: () => landing.drop(),
    onLine: (line) => {
      if (takeIn !== 'notes') return;
      dictateLine = line;
      landing.drop();
    },
    onRefused: (line) => {
      if (takeIn !== 'notes') return;
      dictateLine = line;
    },
  });
  // **A surface that goes abandons its own take**: the layer unmounts when
  // the terminal lowers, and a recording take it owned would strand.
  abandonOnDestroy(() => dictate);

  /** Closes the deck's dictation panel and gives the note field its caret
   *  back, or the take card the keyboard when a take owns the row. */
  function closeDictationPanel(): void {
    dictate.panel = false;
    if (notesField !== null) {
      notesField.focus();
      return;
    }
    // **A take card has replaced the note field**, so the focused panel
    // control would fall to the body as the panel unmounts. Once it is gone,
    // the take's cancel door or the deck root takes the keyboard, as the deck
    // itself does when the card replaces the focused field.
    void tick().then(() => {
      const deck = document.querySelector<HTMLElement>('.tn .hf-ask');
      const active = document.activeElement;
      if (active !== null && active !== document.body && active !== deck) return;
      const cancel =
        deck?.querySelector<HTMLButtonElement>('[aria-label="abandon the take"]') ?? null;
      (cancel ?? deck)?.focus({ preventScroll: true });
    });
  }

  // **Escape closes the deck's dictation panel before the terminal sees it.**
  // The capture-phase listener runs ahead of xterm's own textarea, so one
  // press closes the panel without sending the escape byte to the PTY.
  $effect(() => {
    if (typeof window === 'undefined') return;
    const onDown = (event: KeyboardEvent): void => {
      if (event.key !== 'Escape' || event.repeat) return;
      if (!dictate.panel || !pressedNotes) return;
      event.preventDefault();
      event.stopPropagation();
      closeDictationPanel();
    };
    window.addEventListener('keydown', onDown, true);
    return () => window.removeEventListener('keydown', onDown, true);
  });

  /** Whether the microphone's open has outlasted {@link OPEN_DRAWN_MS}, the
   *  composer's own delay: an open that lands inside it is the press itself,
   *  so a quick press flashes nothing and the deck draws the wait after it. */
  let openingShown = $state(false);
  $effect(() => {
    if (!dictate.opening) {
      openingShown = false;
      return;
    }
    const at = setTimeout(() => {
      openingShown = true;
    }, OPEN_DRAWN_MS);
    return () => {
      clearTimeout(at);
    };
  });

  const rowPhase = $derived(takePhase(dictate, composer.take, seat));
  const rowWire = $derived(takeCounts(dictate, seat));
  const rowSilent = $derived(takeSilenceLine(dictate, seat)?.text ?? null);
  /** What the deck's take card is doing: only a take this deck began, never
   *  this surface's own `phase` (which is never null). */
  const deckPhase = $derived(takeIn === 'notes' ? rowPhase : null);
  /** Whether the deck's own microphone open has outlasted the delay. */
  const deckOpening = $derived(takeIn === 'notes' && openingShown);
  /** Whether the deck may answer: no take, no open in flight and no answer
   *  already crossing. */
  const answers = $derived(
    handOff.current !== null && !handOff.current.sending && deckPhase === null && !deckOpening,
  );

  /** The answer's working line while it crosses, its refusal first, then the
   *  take's line, in the deck's tone vocabulary. */
  const deckLine = $derived.by((): HandoffLine | null => {
    if (handOff.current?.sending === true) return { tone: 'muted', text: 'sending...' };
    const refused = handOff.current?.line ?? null;
    if (refused !== null) return refused;
    if (takeIn !== 'notes' || dictateLine === null) return null;
    return { tone: dictateLine.tone === 'bad' ? 'bad' : 'muted', text: dictateLine.text };
  });

  /** A landed take puts its words at the end of the deck's note, once. */
  $effect(() => {
    const words = landing.place(boxKey(seat), composer.notice, composer.take?.generation ?? null);
    if (words === null) return;
    landing.placed(composer.notice);
    if (handOff.current === null) return;
    notes = joined(notes, words);
    notesField?.focus();
  });

  /** The deck starts blank for each ask: notes, arm, take and dictation state
   *  go with it, so a failed take or open panel does not carry over. */
  let askId: string | null = null;
  $effect(() => {
    const id = handOff.current?.id ?? null;
    if (id === askId) return;
    askId = id;
    // **A take the deck began goes with its ask.** The reset below returns
    // the deck to a plain field; a capture left running would have no stop
    // control and stream until the server's cap. A submitted take is the
    // reader's and is left to land.
    if (takeIn === 'notes') {
      const live = dictate.take;
      if (dictate.opening || (live !== null && !live.submitted)) dictate.act('cancel');
    }
    notes = '';
    landing.drop();
    takeIn = null;
    dictateLine = null;
    pressedNotes = false;
    dictate.panel = false;
  });

  /** The deck's note field, handed over on mount and given back on teardown;
   *  a stable callback, so the field's own effect does not re-run on every
   *  render. */
  function keepNotesField(el: HTMLElement | null): void {
    notesField = el;
  }

  function send(bytes: Uint8Array): void {
    // **The person's input is the hand-off's or their own control.** Outside
    // both this surface is a viewer: the agent owns the terminal, the server
    // refuses the bytes, and sending them here would say the keyboard worked
    // when it did not.
    if (!typing) return;
    const id = surface.id;
    if (id === null) return;
    terminalLink().input(id, bytes);
  }

  function resize(cols: number, rows: number): void {
    const seat = surface.seat;
    const id = surface.id;
    if (seat === null || id === null) return;
    terminalLink().resize(seat, id, cols, rows);
  }

  onMount(() => {
    // **The keyboard goes back where it came from.** Raising the surface
    // focuses the terminal; lowering it returns focus to the door that was
    // used, so a keyboard reader is not dropped at the top of the page.
    const previous = document.activeElement instanceof HTMLElement ? document.activeElement : null;
    const instance = new Xterm({
      allowProposedApi: true,
      cursorBlink: true,
      fontFamily: token('--mono', 'ui-monospace, Menlo, monospace'),
      fontSize: 13,
      lineHeight: 1.15,
      screenReaderMode: true,
      scrollback: 2000,
      theme: palette(),
    });
    const fitted = new FitAddon();
    instance.loadAddon(fitted);
    const unicode = new Unicode11Addon();
    instance.loadAddon(unicode);
    instance.unicode.activeVersion = '11';
    instance.loadAddon(new SearchAddon());
    // **The addons that touch the browser's globals load lazily.** Their UMD
    // wrappers read `self`, which a node test environment has no name for,
    // and a page that never mounts a terminal should not pay for them.
    void (async () => {
      try {
        const { ClipboardAddon } = await import('@xterm/addon-clipboard');
        instance.loadAddon(new ClipboardAddon());
      } catch {
        // Copy and paste stay the browser's own.
      }
      try {
        const { ImageAddon } = await import('@xterm/addon-image');
        instance.loadAddon(new ImageAddon());
      } catch {
        // Sixel and iTerm2 IIP draw nothing rather than failing the surface.
      }
      // **WebGL is an upgrade, never the default**: a renderer that silently
      // fails to paint would draw an empty terminal over a live shell.
      try {
        const { WebglAddon } = await import('@xterm/addon-webgl');
        instance.loadAddon(new WebglAddon());
      } catch {
        // The DOM renderer is already drawing.
      }
    })();
    if (host !== null) {
      instance.open(host);
      fitted.fit();
    }
    // **The attach carries the grid this surface just fitted**, so the first
    // repaint draws at once instead of being skipped for another round trip.
    if (surface.phase === 'opening') {
      void attachSurface(instance.cols, instance.rows);
    }
    instance.onData((data) => {
      // **A finger has no Ctrl or Alt**, so the bar's two sticky keys turn the
      // next character the soft keyboard produces into the control byte or an
      // escape-prefixed one.
      let out = data;
      if (ctrlArmed && data.length === 1) {
        out = String.fromCharCode(data.toUpperCase().charCodeAt(0) & 0x1f);
        ctrlArmed = false;
      }
      if (altArmed) {
        out = `\u001b${out}`;
        altArmed = false;
      }
      send(new TextEncoder().encode(out));
    });
    instance.onResize(({ cols, rows }) => resize(cols, rows));
    instance.attachCustomKeyEventHandler((event) => {
      // **Cmd+W is the window's on the desktop and the tab's in a browser**,
      // so this handler only fires where neither owns the chord - a phone's
      // hardware keyboard - and there it lowers the surface. Ctrl+W is the
      // shell's, except in a browser on Windows or Linux, where the tab
      // keeps it.
      if (event.metaKey && event.key.toLowerCase() === 'w') {
        if (event.type === 'keydown') void closeTerminal();
        // **Defensive only**: xterm yields no data key for meta+w either way,
        // so this return is not what keeps the chord off the PTY.
        return false;
      }
      return true;
    });
    term = instance;
    const stopScreen = onScreen((view) => {
      // **The repaint is laid out at the server's grid.** A client fitted to
      // its own box must not draw a wider screen into it: tell the server
      // the size it has and take the repaint that comes back.
      if (reconcileSurfaceSize(instance.cols, instance.rows)) return;
      instance.write(view.screen);
    });
    const stopOutput = onOutput((frame) => instance.write(frame.bytes));
    phase = surface.phase === 'live' ? 'live' : 'opening';
    reason = surface.reason;
    // A surface store that failed before this mount drew already says why.
    if (surface.phase === 'failed') {
      phase = 'failed';
    }
    const observer = new ResizeObserver(() => {
      if (host === null) return;
      fitted.fit();
    });
    if (host !== null) observer.observe(host);
    instance.focus();
    // **The hardware Back lowers the surface.** A pushed entry makes a
    // browser tab's Back close the terminal rather than leaving the seat.
    if (!pushed) {
      pushed = true;
      const held: unknown = history.state;
      const base = withoutPromptState(
        typeof held === 'object' && held !== null ? (held as Record<string, unknown>) : {},
      );
      history.pushState({ ...base, forgeTerminal: true }, '');
    }
    return () => {
      mounted = false;
      stopScreen();
      stopOutput();
      observer.disconnect();
      instance.dispose();
      term = null;
      // **An entry the surface pushed is taken back with it**, whatever closed
      // it: a strip hide or a Done unmounts without going through `lower`,
      // and a stale entry would eat the reader's next Back.
      if (pushed) {
        pushed = false;
        history.back();
      }
      previous?.focus();
    };
  });

  // A store that fails while the surface is up says so in the bar.
  $effect(() => {
    if (surface.phase === 'failed') {
      phase = 'failed';
      reason = surface.reason;
    } else if (surface.phase === 'live' && phase === 'opening') {
      phase = 'live';
    }
  });

  // **Stdin is the hand-off's, and the surface says so**: outside one the
  // keyboard does nothing rather than feeding a command the person did not
  // ask to join.
  $effect(() => {
    if (term !== null) term.options.disableStdin = !typing;
  });

  // **Taking the keyboard focuses the terminal.** The person presses take
  // control and types: the next keystroke belongs to the shell, not the bar.
  $effect(() => {
    if (controlling() && term !== null) term.focus();
  });

  // **The byte stream stops while the tab is hidden.** A page that cannot draw
  // the frames would only grow the server's backlog; a resume repaints.
  $effect(() => {
    if (typeof document === 'undefined') return;
    const move = (): void => terminalLink().pause(document.hidden);
    document.addEventListener('visibilitychange', move);
    return () => {
      document.removeEventListener('visibilitychange', move);
      terminalLink().pause(false);
    };
  });

  function lower(): void {
    void closeTerminal();
    if (pushed) {
      pushed = false;
      history.back();
    }
  }

  // The person's Back while the surface is up lowers it.
  $effect(() => {
    const back = (): void => {
      if (!pushed || !mounted) return;
      pushed = false;
      void closeTerminal();
    };
    window.addEventListener('popstate', back);
    return () => window.removeEventListener('popstate', back);
  });

  /** The touch bar's sticky modifiers: the next character carries them. */
  let ctrlArmed = $state(false);
  let altArmed = $state(false);

  /** One key the touch bar sends. */
  function key(bytes: string): void {
    send(new TextEncoder().encode(bytes));
    term?.focus();
  }

  const coarse = typeof window !== 'undefined' && window.matchMedia('(pointer: coarse)').matches;
  let touch = $state(coarse);

  $effect(() => {
    if (typeof window === 'undefined') return;
    const query = window.matchMedia('(pointer: coarse)');
    const move = (): void => {
      touch = query.matches;
    };
    query.addEventListener('change', move);
    return () => query.removeEventListener('change', move);
  });
</script>

<div class="tn" role="dialog" aria-modal="true" aria-label="the seat's terminal">
  <!-- **The shared hand-off bar, not a terminal-shaped one.** The same bar
       the browser takeover draws: back to chat, kind mark, title, subtitle
       and the state in words; the parked ask's answers live in the shared
       deck below. -->
  <HandoffBar
    kind="terminal"
    title={barTitle}
    subtitle={barSubtitle}
    state={{ text: stateLine, tone: stateTone }}
    stateClass="tn-state"
    onback={lower}
    {controls}
  />

  {#if phase === 'failed'}
    <div class="tn-state-page" role="status">
      <p>{reason ?? 'the terminal stopped answering'}</p>
    </div>
  {:else}
    <div class="tn-body">
      <div class="tn-screen" bind:this={host}></div>
      {#if phase === 'opening'}
        <p class="tn-opening" role="status">opening the terminal…</p>
      {/if}
    </div>
  {/if}

  {#if touch && phase === 'live'}
    <div
      class="tn-keys"
      role="toolbar"
      aria-label="terminal keys"
      aria-disabled={!typing && !(dictate.panel && pressedNotes)}
    >
      <button
        type="button"
        aria-pressed={ctrlArmed}
        disabled={!typing}
        onclick={() => {
          ctrlArmed = !ctrlArmed;
        }}
      >
        Ctrl
      </button>
      <button
        type="button"
        aria-pressed={altArmed}
        disabled={!typing}
        onclick={() => {
          altArmed = !altArmed;
        }}
      >
        Alt
      </button>
      <button
        type="button"
        disabled={!typing && !(dictate.panel && pressedNotes)}
        onclick={() => {
          if (dictate.panel && pressedNotes) closeDictationPanel();
          else key('\x1b');
        }}
      >
        Esc
      </button>
      <button type="button" disabled={!typing} onclick={() => key('\t')}> Tab </button>
      <button type="button" disabled={!typing} onclick={() => key('\x03')}> ^C </button>
      <button type="button" disabled={!typing} onclick={() => key('\x1b[A')}> ↑ </button>
      <button type="button" disabled={!typing} onclick={() => key('\x1b[B')}> ↓ </button>
      <button type="button" disabled={!typing} onclick={() => key('\x1b[D')}> ← </button>
      <button type="button" disabled={!typing} onclick={() => key('\x1b[C')}> → </button>
      <button type="button" disabled={!typing} onclick={() => key('\r')}> Enter </button>
      <button type="button" disabled={!typing} onclick={() => key('/')}>/</button>
      <button type="button" disabled={!typing} onclick={() => key('-')}>-</button>
      <button type="button" disabled={!typing} onclick={() => key('|')}>|</button>
      <button type="button" disabled={!typing} onclick={() => key('~')}>~</button>
    </div>
  {/if}

  {#if handOff.current !== null}
    <!-- **The ask's deck sits on the raised layer**: the dock is behind it,
         so the reason and the answers are here while the ask is parked. -->
    <HandoffAsk
      reason={handOff.current.reason}
      bind:notes
      {dictation}
      {dictate}
      take={composer.take}
      phase={deckPhase}
      wire={rowWire}
      silent={rowSilent}
      opening={deckOpening}
      line={deckLine}
      placeholder="an optional note for the agent"
      holdable={true}
      onpress={() => {
        pressedNotes = true;
      }}
      onhold={() => {
        pressedNotes = true;
      }}
      panel={dictationPanel}
      onabandon={() => {
        landing.drop();
        dictate.act('cancel');
      }}
      ondismiss={() => {
        dictateLine = null;
      }}
      {answers}
      primaryLabel="Done"
      onprimary={(text: string) => handOff.current?.respond('done', text)}
      onfeedback={(text: string) => {
        if (text !== '') handOff.current?.respond('feedback', text);
      }}
      onnotnow={(text: string) => handOff.current?.respond('not_now', text)}
      onenter={() => {
        if (answers && notes.trim() !== '') handOff.current?.respond('feedback', notes);
      }}
      field={keepNotesField}
    />
  {/if}
</div>

{#snippet controls()}
  {#if phase === 'live'}
    <!-- **The person takes the keyboard explicitly**, during a hand-off
         too: the ask raises the surface as a viewer, and this press is
         what lets them type. The agent's own call takes it back. **The
         press is drawn** while the server answers, and a refusal lands
         in the state line. -->
    <button
      type="button"
      class="hf-btn tn-control"
      aria-pressed={controlling()}
      disabled={surface.control_pending !== null}
      onclick={() => controlTerminal(!controlling())}
    >
      {surface.control_pending === true
        ? 'taking control...'
        : surface.control_pending === false
          ? 'releasing...'
          : controlling()
            ? 'release control'
            : 'take control'}
    </button>
  {/if}
{/snippet}

{#snippet dictationPanel()}
  {#if dictate.panel && pressedNotes}
    <DictationPanel
      {connection}
      {axes}
      {defaults}
      bind={composer.bind}
      mode={composer.mode}
      {device}
      onaxes={setAxes}
      ondevice={setDevice}
      onclose={closeDictationPanel}
    />
  {/if}
{/snippet}

<style>
  .tn {
    position: fixed;
    inset: 0;
    z-index: 40;
    display: flex;
    flex-direction: column;
    background: var(--bg);
  }
  /* The same bytes, whichever way the role points: `release control` is the
     wider label, so the acts keep one width through a take and a release. */
  .tn-control {
    min-width: 153px;
  }
  .tn-body {
    position: relative;
    flex: 1;
    min-height: 0;
  }
  .tn-screen {
    position: absolute;
    inset: 0;
    padding: 6px;
  }
  .tn-opening {
    position: absolute;
    inset: 0;
    display: grid;
    place-items: center;
    color: var(--muted);
    pointer-events: none;
  }
  .tn-state-page {
    flex: 1;
    display: grid;
    place-items: center;
    color: var(--bad);
    padding: 24px;
  }
  .tn-keys {
    display: flex;
    flex-wrap: wrap;
    gap: 6px;
    padding: 8px;
    border-top: 1px solid var(--line);
    background: var(--s1);
  }
  .tn-keys button {
    min-width: 44px;
    min-height: 44px;
    border: 1px solid var(--line);
    border-radius: 8px;
    background: var(--s2);
    color: var(--text);
    font: inherit;
  }
  /* **An inert key is drawn inert**: the key bar keeps its own colours, so
     the state has to be said rather than left to the platform's default. */
  .tn-keys button:disabled {
    opacity: 0.45;
    cursor: default;
  }
  .tn-keys button:disabled:hover {
    background: var(--s2);
  }
</style>
