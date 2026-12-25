/**
 * The interaction state machine every strip segment shares.
 *
 * **One copy, because the nine segments are siblings by construction.** A
 * strip segment is a toggle button and a panel portaled to the body: hover and
 * focus open the panel, leaving arms a 120ms grace so crossing the gap into the
 * panel lands, a leave is ignored while the panel or one of its rows still
 * holds the pointer or focus, Escape closes it and puts focus back on the
 * toggle, and a tap's compatibility mousedown must not open the panel for the
 * click that follows to close it again.
 *
 * The component keeps its own markup and bindings (its element refs come in as
 * accessors), and any state that is its own: Processes snapshots its row order
 * on open and drops it on close through the hooks, Git follows the open state
 * for its reveal and clock, Subagent follows its list's foot.
 *
 * **Must be called during component initialisation**: its effects belong to
 * the component that draws the segment, and the factory has no lifetime of
 * its own.
 */
import { panelStyle } from './strip-panel';

/** What the segment hands the controller: its two elements and its open hooks. */
export interface StripControllerOptions {
  /** The segment root the toggle and (before portal) the panel hang from. */
  seg: () => HTMLElement | null;
  /** The panel, which is portaled to the body while open. */
  list: () => HTMLElement | null;
  /** Runs as the panel opens, before it draws; Processes holds its order from it. */
  onOpen?: () => void;
  /** Runs every time the panel closes; Processes drops its held order here. */
  onClose?: () => void;
}

/** The state and handlers a strip segment binds to its markup. */
export interface StripController {
  /** Whether the panel is drawn. */
  readonly open: boolean;
  /** The panel's measured caps, remeasured every frame while open. */
  readonly limits: string;
  /** Whether the pointer can hover, which a finger cannot. */
  hovering: (event: PointerEvent) => boolean;
  /** Opens the panel; the pointer enter path and Git's commit reveal call it. */
  hold: () => void;
  /** The toggle's click: closes an open panel, else opens it. */
  toggle: () => void;
  /** Closes the panel now: a row pick, or Escape once focus has returned. */
  close: () => void;
  /** Arms the grace on leaving; bound to focusout. */
  release: (event?: FocusEvent) => void;
  /** Pointer enter on a hover-capable pointer opens and holds; bound to pointerenter. */
  enter: (event: PointerEvent) => void;
  /** Pointer leave on a hover-capable pointer arms the grace; bound to pointerleave. */
  leave: (event: PointerEvent) => void;
  /** The toggle took focus: opens from it unless a press put it there. */
  focusIn: () => void;
  /** Escape closes the panel and returns focus to the toggle; bound to keydown. */
  escape: (event: KeyboardEvent) => void;
}

export function stripController(options: StripControllerOptions): StripController {
  let open = $state(false);
  let limits = $state('');
  /** A beat of grace on leaving, so crossing the gap into the list lands. */
  let closing: ReturnType<typeof setTimeout> | null = null;
  /** A compatibility press is in flight (the measured chromium tap order). */
  let pointed = false;

  $effect(() => {
    if (!open) return;
    // **While the panel is open it follows the layout it hangs in.** The
    // style is measured once at the open, and an ordinary reflow - a
    // segment's live figures re-wrapping, the composer growing and lifting
    // the strip, a new segment appearing beside it - would otherwise leave
    // the panel where the old geometry put it, off the screen again. A frame
    // loop while the panel is open (it closes on leave) re-measures; the
    // write lands only when the string changes.
    let raf = requestAnimationFrame(function tick() {
      limits = panelStyle(options.seg());
      raf = requestAnimationFrame(tick);
    });
    return () => cancelAnimationFrame(raf);
  });

  $effect(() => {
    const press = () => (pointed = true);
    const letGo = () => (pointed = false);
    window.addEventListener('mousedown', press);
    window.addEventListener('mouseup', letGo);
    window.addEventListener('click', letGo);
    window.addEventListener('pointercancel', letGo);
    return () => {
      window.removeEventListener('mousedown', press);
      window.removeEventListener('mouseup', letGo);
      window.removeEventListener('click', letGo);
      window.removeEventListener('pointercancel', letGo);
    };
  });

  // A grace timer armed when the segment unmounts is nobody's to fire: the
  // component that owned the panel is gone.
  $effect(() => () => {
    if (closing !== null) clearTimeout(closing);
    closing = null;
  });

  /** A pointer that can hover, which a finger cannot. */
  function hovering(event: PointerEvent): boolean {
    return event.pointerType === 'mouse';
  }

  function hold(): void {
    if (closing !== null) clearTimeout(closing);
    closing = null;
    if (!open) {
      options.onOpen?.();
      limits = panelStyle(options.seg());
    }
    open = true;
  }

  function close(): void {
    if (closing !== null) clearTimeout(closing);
    closing = null;
    if (!open) return;
    open = false;
    options.onClose?.();
  }

  function toggle(): void {
    if (open) close();
    else hold();
  }

  /**
   * Leaving arms the close.
   *
   * **Pointer and keyboard leave differently, and the portaled panel is not
   * inside the segment any more.** A pointer leave whose event carries no
   * related target fires over the panel's own gap, so the segment's and the
   * panel's own hover are checked, and a leave may close while the TOGGLE
   * holds focus but not while a list ROW does - closing would unmount the row
   * the reader is on. A blur is leaving only when focus moves outside the
   * segment and its panel at all.
   */
  function release(event?: FocusEvent): void {
    if (event === undefined) {
      if (options.seg()?.matches(':hover') === true) return;
      // The panel is portaled to the body (`use:portal`), so moving off the
      // segment into the panel is not a departure.
      if (options.list()?.matches(':hover') === true) return;
      const active = document.activeElement;
      const list = options.list();
      if (list !== null && active instanceof Node && list.contains(active)) return;
      arm();
      return;
    }
    const next = event.relatedTarget ?? document.activeElement;
    // The panel is portaled to the body (`use:portal`), so focus moving INTO
    // it is not a departure - the segment can no longer contain it.
    const seg = options.seg();
    const list = options.list();
    if (
      next instanceof Node &&
      ((seg !== null && seg.contains(next)) || (list !== null && list.contains(next)))
    ) {
      return;
    }
    arm();
  }

  function arm(): void {
    if (closing !== null) clearTimeout(closing);
    closing = setTimeout(() => {
      closing = null;
      close();
    }, 120);
  }

  /** The toggle took focus: opening from it, unless a press put it there. */
  function focusIn(): void {
    if (pointed) {
      pointed = false;
      return;
    }
    hold();
  }

  /** Put focus back on the toggle, which is where a dismissal leaves a reader. */
  function toToggle(): void {
    options.seg()?.querySelector('button')?.focus();
  }

  function escape(event: KeyboardEvent): void {
    if (event.key !== 'Escape') return;
    // Focus first: the focusin that follows sets `open` back, so closing
    // after it is the close that sticks.
    toToggle();
    close();
  }

  function enter(event: PointerEvent): void {
    if (hovering(event)) hold();
  }

  function leave(event: PointerEvent): void {
    if (hovering(event)) release();
  }

  return {
    get open() {
      return open;
    },
    get limits() {
      return limits;
    },
    hovering,
    hold,
    toggle,
    close,
    release,
    enter,
    leave,
    focusIn,
    escape,
  };
}
