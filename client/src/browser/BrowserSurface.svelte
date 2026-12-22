<script lang="ts">
  /**
   * The browser takeover's page area: the whole screen under the dock's bar.
   *
   * **The bar is the dock's** - it carries the hand-off's actions and the
   * feedback line, with the same words row, take card and mic as every other
   * box. This component is the picture and the states before a frame lands.
   */
  import { onMount, untrack } from 'svelte';

  import { platform } from '../platform';
  import { isSupersededAnswer } from '../platform/picker';
  import { noteBrowserInput, noteBrowserPaint } from '../perf';
  import type {
    BrowserDownloadWire,
    BrowserFileWire,
    BrowserInputEvent,
    InputModifiers,
  } from '../protocol';
  import { report } from '../report';
  import type { BrowserFrame, Connection } from '../socket';
  import { browserChordOf, editingKeyOf, isPaneChord, type BrowserChord } from './chords';
  import { drawsCanvas, focusBar, keptFrame, navigateBrowser } from './link';
  import { pagePoint } from './point';
  import {
    claimSurfaceMount,
    closeSurface,
    holdsControl,
    pageArea,
    setRegion,
    surface,
    surfaceMountIsCurrent,
  } from './surface.svelte';

  let { connection }: { connection: Connection } = $props();

  let pageEl: HTMLDivElement;

  /** The page's own picture, painted on this canvas on every client. */
  let canvasEl = $state<HTMLCanvasElement | null>(null);
  const painting = drawsCanvas();

  /**
   * **The page paints the frames itself.** The server relays each one to
   * this page (a WebP still); the canvas takes it whole, and a frame that
   * cannot be decoded is dropped rather than tearing the surface down - the
   * next paint is a fresh picture.
   */
  $effect(() => {
    if (!painting) return;
    return connection.onBrowserFrame((frame) => void paint(frame));
  });

  // **A surface that mounts late asks for the newest frame.** The attach's
  // key frame lands while this component is still `opening` - the canvas
  // exists only in the live branch - and a still page never repaints; the
  // link keeps the newest one, so the ask waits for the canvas.
  $effect(() => {
    if (!painting || surface.phase !== 'live') return;
    // **A tab switch is a new picture**: the previous tab's last frame stays
    // in the link until another arrives, so the kept frame is asked again
    // for the tab that is now viewed.
    void surface.tab;
    void askKept();
  });

  /**
   * **The kept-frame ask is retried.** It can land before the canvas is
   * bound, or before the attach's key frame reaches the link; a single ask
   * that missed left a still page blank for good. Ten tries at 100 ms cover
   * the mount and the attach, and stop at the first frame drawn.
   */
  async function askKept(tries = 0): Promise<void> {
    if (surface.phase !== 'live') return;
    const frame = await keptFrame();
    if (frame !== null && (await paint(frame))) return;
    if (tries >= 10) return;
    await new Promise((resolve) => setTimeout(resolve, 100));
    if (surface.phase === 'live') await askKept(tries + 1);
  }

  /** The newest sequence the canvas drew, per tab: an older frame for any
   *  tab must not paint over the one already there. */
  const painted: Record<string, number> = {};

  /**
   * **The page the last painted frame shows**, in its own CSS pixels: the
   * space a gesture is sent in. Not the canvas box and not this surface's
   * area - an agent's `browser_resize` under the controller lays the page
   * out at another size, and the picture is letterboxed in this one.
   */
  let picturePage = $state<{ width: number; height: number } | null>(null);

  /** Draw one frame, answering whether it became the picture. */
  async function paint(frame: BrowserFrame): Promise<boolean> {
    const canvas = canvasEl;
    if (canvas === null) return false;
    // **Only the viewed tab paints, and only once both ids are named.** A
    // frame that raced the attach (the previous profile's or tab's, after a
    // re-attach) would otherwise paint under a null id; the kept-frame ask
    // waits for `live`, which is the same `browser_view` that sets them.
    if (
      surface.id === null ||
      surface.tab === null ||
      frame.profile !== surface.id ||
      frame.tab !== surface.tab
    ) {
      console.debug(
        'a frame for another tab was dropped',
        frame.profile,
        frame.tab,
        surface.id,
        surface.tab,
      );
      return false;
    }
    // **A relayed frame can overtake an older one** on the way through the
    // page; painting it would put a stale picture over the newest. The tab's
    // own last sequence is the one it compares against.
    const key = `${frame.profile}:${frame.tab}`;
    const drawn = painted[key];
    if (drawn !== undefined && frame.seq <= drawn) return false;
    let bitmap: ImageBitmap;
    try {
      // A fresh backing buffer: the frame's view may be a slice of a shared
      // one, which a Blob refuses.
      const part = new Uint8Array(frame.bytes);
      bitmap = await createImageBitmap(new Blob([part], { type: 'image/webp' }));
    } catch (why) {
      // **A frame this page cannot decode is said**, not dropped quietly.
      console.debug(
        'a relayed frame did not decode (event_name client_browser_frame_undecodable)',
        frame.width,
        frame.height,
        why,
      );
      return false;
    }
    // **The decode is an await, and a newer paint can land inside it.** The
    // sequence is checked again here or the older decode finishes last and
    // paints over the newer picture.
    const now = painted[key];
    if (now !== undefined && frame.seq <= now) {
      bitmap.close();
      return false;
    }
    canvas.width = frame.width;
    canvas.height = frame.height;
    canvas.getContext('2d')?.drawImage(bitmap, 0, 0);
    bitmap.close();
    painted[key] = frame.seq;
    picturePage = { width: frame.page_width, height: frame.page_height };
    noteBrowserPaint(frame.seq, frame.tab, surface.attachedProfile ?? surface.profile);
    return true;
  }

  /** The picture a gesture is measured against: its box on screen, and the
   *  page it shows.
   *
   *  **The canvas is scaled to fit and may be letterboxed**, so its element's
   *  pixels are not always the page's: the frame names the page it was
   *  painted from, and every measure maps through both. Before a frame lands
   *  the surface's own area is the only page known. */
  function picture(): { box: DOMRect; page: { width: number; height: number } } | null {
    const canvas = canvasEl;
    const page = picturePage ?? pageArea();
    if (canvas === null || page === null) return null;
    return { box: canvas.getBoundingClientRect(), page };
  }

  /** A gesture's point, in the PAGE's own CSS pixels. */
  function point(event: { clientX: number; clientY: number }): { x: number; y: number } {
    const shown = picture();
    if (shown === null) return { x: 0, y: 0 };
    return pagePoint(event.clientX, event.clientY, shown.box, shown.page);
  }

  function modifiers(event: {
    altKey: boolean;
    ctrlKey: boolean;
    metaKey: boolean;
    shiftKey: boolean;
  }): InputModifiers {
    return {
      alt: event.altKey,
      control: event.ctrlKey,
      meta: event.metaKey,
      shift: event.shiftKey,
    };
  }

  /**
   * One gesture to the page, marked for the perf log where it leaves.
   * **A pointer move is a stream**, one per frame at a mouse's speed, so it
   * is not a mark: the file is a latency record, not a gesture log.
   */
  function input(event: BrowserInputEvent): void {
    // **A gesture the socket refused never left**, so it is not marked: the
    // log would pair it with a frame it never asked for.
    if (!connection.browserInput(event)) return;
    const name = markOf(event);
    if (name !== null && surface.tab !== null) {
      noteBrowserInput(name, surface.tab, surface.attachedProfile ?? surface.profile);
    }
  }

  /** What a gesture is called in the log, or `null` where it is not a step. */
  function markOf(event: BrowserInputEvent): string | null {
    switch (event.kind) {
      case 'mouse':
        return event.action === 'move' ? null : `mouse:${event.action}`;
      case 'wheel':
        return 'wheel';
      // **A key's release is not a gesture of its own**: the press is where
      // the page was told, and pairing the frame with the release would
      // measure from the wrong end of the keystroke.
      case 'key':
        return event.down ? 'key' : null;
      case 'text':
        return 'text';
    }
  }

  /** **Only the controller's gestures go out**: the server refuses the rest,
   *  and the bar's Take control is the door to the role. */
  function send(action: 'move' | 'press' | 'release', event: PointerEvent): void {
    if (!holdsControl()) return;
    const { x, y } = point(event);
    const gesture: BrowserInputEvent = {
      kind: 'mouse',
      action,
      x,
      y,
      button: 0,
      // **A double click is the count the DOM already decided**, so the page
      // gets the second click as one rather than two singles.
      clicks: event.detail > 0 ? event.detail : 1,
      modifiers: modifiers(event),
    };
    input(gesture);
  }

  /** One-finger state, for the phone's own gestures. */
  let touch: {
    id: number;
    x: number;
    y: number;
    lastX: number;
    lastY: number;
    moved: boolean;
  } | null = null;
  /** The field the phone's keyboard types into. */
  let imeEl = $state<HTMLInputElement | null>(null);

  /**
   * **The shell's macOS key monitor claims the menu's chords only while the
   * page field holds the keyboard.** That is the state the person sees: the
   * takeover is live, this viewer drives it, and the hidden field has focus.
   */
  function pageHasKeyboard(): boolean {
    return (
      surface.phase === 'live' &&
      holdsControl() &&
      imeEl !== null &&
      typeof document !== 'undefined' &&
      document.hasFocus() &&
      document.activeElement === imeEl
    );
  }

  /** Bumped on every focus change so the effect below re-reads the holder. */
  let keyboardTick = $state(0);
  /** The last state sent to the shell, so focus chatter sends no repeats. */
  let sentKeyboard: boolean | null = null;

  function bumpKeyboard(): void {
    keyboardTick = untrack(() => keyboardTick) + 1;
  }

  /**
   * Send the shell one keyboard claim. **A failed tell clears the latch when
   * it still names this state**, so the next focus change retries rather
   * than the shell staying told the wrong thing.
   */
  function sendKeyboard(active: boolean): void {
    sentKeyboard = active;
    platform()
      .setBrowserKeyboard(active)
      .catch((why: unknown) => {
        if (sentKeyboard === active) sentKeyboard = null;
        report('the shell was not told whether the page holds the keyboard', why);
      });
  }

  function tellKeyboard(): void {
    const active = pageHasKeyboard();
    surface.pageKeys = active;
    if (sentKeyboard === active) return;
    sendKeyboard(active);
  }

  /**
   * Drop the shell's keyboard claim: before a native picker or save dialog
   * opens, and when the window blurs or the page unloads. **The shell must
   * never keep claiming the menu's chords while something else holds the
   * keyboard.**
   */
  function clearKeyboardClaim(): void {
    surface.pageKeys = false;
    sentKeyboard = false;
    sendKeyboard(false);
  }

  $effect(() => {
    void keyboardTick;
    tellKeyboard();
  });

  /** **The pane chord from the bar asks the page field for the keyboard.** */
  function focusPagePane(): void {
    if (surface.phase !== 'live' || !holdsControl()) return;
    imeEl?.focus({ preventScroll: true });
    bumpKeyboard();
  }

  /**
   * The text the last composition committed. **Some platforms re-fire it as
   * an `input` after `compositionend`**; matching it once keeps the page from
   * receiving the same words twice. **The latch is one turn's**: a later
   * direct insert of the same string is not the commit re-firing, so the
   * latch is cleared on the next task rather than kept until a mismatch.
   *
   * **Not device-verified**: the emulator run drove typed text, Backspace and
   * swipe; the composition path itself is not.
   */
  let composedText: string | null = null;

  /**
   * **The field takes the keyboard for the page.** The canvas is not
   * focusable, so a click on it moves focus to the body and every key is
   * lost until something else takes focus - measured on the web. On a fine
   * pointer this is the click's own doing; on the phone the effect raises it
   * only for an editable answer, while a tap raises it whenever the page's
   * last answer is editable - a field that still holds focus - which is why
   * a button tap can raise it for the beat before the page's report drops it.
   */
  function takeKeyboard(): void {
    imeEl?.focus({ preventScroll: true });
    bumpKeyboard();
    // **The browser clears the focus its own gesture handling did not set**;
    // the next frame puts it back (measured on the dev stack). **On a coarse
    // pointer a drop that lands in between is the page's answer and outranks
    // this frame**, so the refocus re-reads the editable state there; a fine
    // pointer's keyboard is physical and its refocus must run whatever the
    // page's focus answer says - a click on a button reports `false`, which
    // is the normal state on the web and the desktop.
    const fine = typeof matchMedia !== 'undefined' && matchMedia('(pointer: fine)').matches;
    const refocus = (): void => {
      const follows = fine || surface.editable !== false;
      if (follows && holdsControl() && document.activeElement !== imeEl) {
        imeEl?.focus({ preventScroll: true });
        bumpKeyboard();
      }
    };
    if (typeof requestAnimationFrame === 'undefined') refocus();
    else requestAnimationFrame(refocus);
  }

  function press(event: PointerEvent): void {
    if (event.pointerType === 'touch') {
      if (!holdsControl()) return;
      // One finger at a time: a second finger's press is not a new gesture.
      if (touch !== null) return;
      canvasEl?.setPointerCapture?.(event.pointerId);
      touch = {
        id: event.pointerId,
        x: event.clientX,
        y: event.clientY,
        lastX: event.clientX,
        lastY: event.clientY,
        moved: false,
      };
      return;
    }
    canvasEl?.setPointerCapture?.(event.pointerId);
    // **A mouse's press keeps the keyboard on the page**: the click moves
    // focus to the body, so the hidden field takes it again.
    if (holdsControl()) takeKeyboard();
    send('press', event);
  }

  function move(event: PointerEvent): void {
    if (event.pointerType === 'touch') {
      if (touch === null || touch.id !== event.pointerId || !holdsControl()) return;
      // **Both axes count.** A horizontal drag measured only on y never
      // became a scroll, so the lift sent a click at the end of it.
      const liftedX = Math.abs(event.clientX - touch.x);
      const liftedY = Math.abs(event.clientY - touch.y);
      if (!touch.moved && (liftedX > 6 || liftedY > 6)) touch.moved = true;
      if (touch.moved) {
        // **A finger's drag is a scroll, not a mouse drag.** A page scrolls
        // under a swipe; sending it as a held mouse button selected text and
        // dragged links instead.
        const shown = picture();
        if (shown === null) return;
        const { box, page } = shown;
        const { x, y } = pagePoint(event.clientX, event.clientY, box, page);
        // **A finger's displacement is the page's own too.** A scaled picture
        // - another surface's layout, or an agent's resize under the
        // controller - moves the page by its CSS pixels: a 39 px swipe over a
        // 390 px picture of a 1280 px page scrolls 128, not 39.
        const scaleX = box.width > 0 ? page.width / box.width : 1;
        const scaleY = box.height > 0 ? page.height / box.height : 1;
        // **The wire's deltas are the wheel's own**, so each is inverted
        // from the finger's motion: a finger moving up scrolls down, and a
        // finger moving left scrolls right.
        const dx = (event.clientX - touch.lastX) * scaleX;
        const dy = (event.clientY - touch.lastY) * scaleY;
        input({
          kind: 'wheel',
          x,
          y,
          delta_x: -dx,
          delta_y: -dy,
          modifiers: modifiers(event),
        });
        touch.lastX = event.clientX;
        touch.lastY = event.clientY;
      }
      return;
    }
    // **A hover is the page's too**: CSS `:hover`, menus and tooltips all
    // follow a pointer with no button held, so every move crosses rather
    // than only a drag.
    send('move', event);
  }

  function release(event: PointerEvent): void {
    if (event.pointerType === 'touch') {
      if (touch === null || touch.id !== event.pointerId) return;
      const tapped = !touch.moved;
      touch = null;
      if (tapped && holdsControl()) {
        // **A tap is only a click.** Whether the keyboard rises is the
        // page's answer, not the tap's: the host reports when the focused
        // node is editable, and the field follows that - so tapping a
        // button, a link or empty page raises nothing unless a field still
        // holds focus (that tap's raise is the next paragraph).
        //
        // **An editable node that already holds focus still needs this
        // tap.** The host reports changes, so a field that never lost the
        // page's focus reports nothing when it is tapped again - and after
        // the phone dismissed its keyboard, that tap is the only way back
        // to typing. A button, a link or empty page reports `false`, so this
        // is not the every-tap keyboard the defect was.
        //
        // **`null` is a server older than the answer**, and the only way to
        // type into its pages is this tap: the field has nothing to follow,
        // so the old every-tap behaviour stands.
        if (surface.editable !== false) takeKeyboard();
        // A tap is the page's click: one press and its release at the point.
        const { x, y } = point(event);
        const gesture: BrowserInputEvent = {
          kind: 'mouse',
          action: 'press',
          x,
          y,
          button: 0,
          clicks: 1,
          modifiers: modifiers(event),
        };
        input(gesture);
        input({ ...gesture, action: 'release' });
      }
      return;
    }
    send('release', event);
  }

  /**
   * **A cancelled touch is dropped, never turned into a click.** The system
   * cancels a gesture for an edge-back, the notification shade, a
   * backgrounding or the keyboard sliding up; running the tap path there
   * activated whatever was under the finger. A mouse cancellation still owes
   * the page its release.
   */
  function cancel(event: PointerEvent): void {
    if (event.pointerType === 'touch') {
      if (touch !== null && touch.id === event.pointerId) touch = null;
      return;
    }
    send('release', event);
  }

  /**
   * **One handler for the chords the page claims**, whether they arrived as a
   * DOM keydown or from the shell's macOS key monitor. Cmd+V's text rides the
   * shell event; a DOM Cmd+V never reaches here, because the hidden field's
   * own paste carries it.
   */
  function runChord(chord: BrowserChord, text: string | null = null): void {
    if (surface.phase !== 'live') return;
    switch (chord) {
      case 'w':
        void closeSurface();
        return;
      case '[':
        void navigateBrowser('back');
        return;
      case ']':
        void navigateBrowser('forward');
        return;
      case 'v':
        if (text !== null && text !== '') input({ kind: 'text', text });
        return;
      case 'a':
      case 'c':
      case 'x':
      case 'z': {
        const edit = editingKeyOf(chord);
        const gesture: BrowserInputEvent = {
          kind: 'key',
          down: true,
          key: edit.key,
          code: edit.code,
          windows_vk: edit.windows_vk,
          modifiers: { alt: false, control: false, meta: true, shift: false },
        };
        input(gesture);
        input({ ...gesture, down: false });
        return;
      }
    }
  }

  /**
   * **The hidden field's keyboard types into the page.** The canvas has no
   * fields of its own, so a hidden field takes the keyboard and the IME;
   * printable text crosses as text, which the server sends as a key press for
   * a single printable ASCII character, and the named keys (Enter, Backspace,
   * Tab, the arrows) cross as key events. **The page's own focus is what
   * raises it on its own** - an editable node, reported by the host; a tap
   * raises it while the page's last answer is editable, and a watcher never
   * gets a keyboard over a page it cannot drive.
   */
  function keydown(event: KeyboardEvent): void {
    if (event.isComposing) return;
    // **The pane chords move the keyboard between the two panes and never
    // reach the remote page**, whichever pane holds it.
    if (isPaneChord(event)) {
      event.preventDefault();
      event.stopPropagation();
      if (holdsControl()) {
        const ask = focusBar();
        if (ask !== null) {
          void ask.catch((why: unknown) => console.warn('the keyboard did not go to the bar', why));
        }
      }
      return;
    }
    if (!holdsControl()) return;
    const chord = browserChordOf(event);
    if (chord !== null) {
      // **Cmd+V stays the hidden field's own paste**: the input event it
      // raises carries the text on to the remote page, so the keydown must
      // reach the field rather than being forwarded as a key.
      if (chord === 'v') return;
      // **Cmd+W, Cmd+[ and Cmd+] are the host's on the DOM**: a browser tab
      // reserves them for closing the tab and walking history, so the page
      // leaves them alone. The macOS shell's key monitor forwards them while
      // the page field holds the keyboard.
      if (chord === 'w' || chord === '[' || chord === ']') return;
      event.preventDefault();
      event.stopPropagation();
      runChord(chord);
      return;
    }
    const named = event.key.length > 1 || event.ctrlKey || event.metaKey || event.altKey;
    if (!named) return;
    if (['Shift', 'Control', 'Alt', 'Meta', 'CapsLock'].includes(event.key)) return;
    const gesture: BrowserInputEvent = {
      kind: 'key',
      down: true,
      key: event.key,
      code: event.code,
      // **Chromium edits named keys by their virtual key code**: Backspace
      // and Enter with a zero code move nothing on the page.
      windows_vk: event.keyCode,
      modifiers: modifiers(event),
    };
    input(gesture);
    input({ ...gesture, down: false });
    if (
      event.key === 'Enter' ||
      event.key === 'Backspace' ||
      event.key === 'Tab' ||
      event.key === 'Escape' ||
      event.key.startsWith('Arrow')
    ) {
      event.preventDefault();
    }
  }

  function beforeinput(event: InputEvent): void {
    if (!holdsControl() || event.isComposing) return;
    if (event.inputType === 'insertText' && typeof event.data === 'string' && event.data !== '') {
      input({ kind: 'text', text: event.data });
      event.preventDefault();
    }
  }

  /**
   * **A keyboard that inserts without a `beforeinput` still types.** Some
   * WebView IME paths set the field's value directly (and so does Chromium's
   * own `Input.insertText`); the value that landed is the text the page is
   * owed, and it is cleared so the next entry does not append to it.
   */
  function typed(event: Event): void {
    if (!holdsControl()) return;
    if (event instanceof InputEvent && event.isComposing) return;
    const value = imeEl?.value ?? '';
    if (value === '') return;
    if (composedText !== null && value === composedText) {
      // The composition's own commit, re-fired as an input: already sent.
      composedText = null;
      if (imeEl !== null) imeEl.value = '';
      return;
    }
    composedText = null;
    input({ kind: 'text', text: value });
    if (imeEl !== null) imeEl.value = '';
  }

  function composed(event: CompositionEvent): void {
    const data = event.data;
    if (holdsControl() && data !== '') {
      input({ kind: 'text', text: data });
      composedText = data;
      // **A re-fired input lands in this turn**; clearing on the next task
      // keeps a later identical insert from being swallowed.
      setTimeout(() => {
        if (composedText === data) composedText = null;
      }, 0);
    }
    // The committed text belongs to the page now; the field must not keep a
    // copy that the next composition would append to.
    if (imeEl !== null) imeEl.value = '';
  }

  // **A watcher never keeps the keyboard.** A surface that loses control
  // gives the field up. **A mouse that takes control can type at once**: a
  // fine pointer's keyboard is physical, so the field simply follows the
  // role as it always did.
  //
  // **A finger's keyboard follows the page's focus instead.** The server's
  // `browser_view` says whether the page's focused node is editable - the
  // browser host's answer, never a guess at a canvas - and this raises the
  // field while it is true and drops it when it turns false, so the effect
  // never opens the keyboard for a non-editable node. **A tap is the other
  // hand**: it raises the keyboard while a field's focus still stands, and
  // the page's next report drops it (the button-tap beat).
  //
  // **`null` is a server older than the answer**, which has no focus to
  // follow: the tap path is the only way to type there, so this effect
  // leaves the field alone rather than guessing either way.
  $effect(() => {
    if (!painting) return;
    if (!holdsControl()) {
      imeEl?.blur();
      surface.pageKeys = false;
      return;
    }
    if (typeof matchMedia !== 'undefined' && matchMedia('(pointer: fine)').matches) {
      imeEl?.focus({ preventScroll: true });
      bumpKeyboard();
      return;
    }
    if (surface.editable === true) takeKeyboard();
    else if (surface.editable === false) {
      imeEl?.blur();
      bumpKeyboard();
    }
  });

  /**
   * The newest file dialog this surface was asked to answer, with the tab it
   * belongs to: a native chooser can resolve after a newer dialog or another
   * tab has replaced it, and an answer for that stale id would be refused.
   */
  let latestDialog: { id: number; tab: number } | null = null;

  /** Answer a page's file chooser with the picked files, or none on cancel or error. */
  async function answerFileDialog(id: number, multiple: boolean): Promise<void> {
    let files: BrowserFileWire[] = [];
    // **A native chooser takes the keyboard away from the page**: the shell
    // stops claiming the menu's chords while the panel is up and is told the
    // page's state again once it closes.
    clearKeyboardClaim();
    try {
      files = await platform().chooseFiles({ id, multiple });
    } catch (why) {
      report('a browser file chooser could not be read', why);
    } finally {
      bumpKeyboard();
    }
    // **A superseded chooser answers no dialog**: the server's outstanding
    // ask has moved to the newer dialog (or another tab), so an answer for
    // this stale id would be refused. A cancel is still a real empty answer
    // for the current id.
    if (latestDialog === null || latestDialog.id !== id || latestDialog.tab !== surface.tab) return;
    if (isSupersededAnswer(files)) return;
    connection.browserFileAnswer(id, files);
  }

  /** Save one finished download, drawing the refusal words the platform returns. */
  async function saveBrowserDownload(message: BrowserDownloadWire): Promise<void> {
    surface.downloadRefusal = null;
    // **A native save panel takes the keyboard away from the page**: clear
    // the shell's claim before it opens and tell it again after.
    clearKeyboardClaim();
    try {
      const refusal = await platform().saveDownload({
        tab: message.tab ?? null,
        name: message.name,
        data: message.data ?? null,
        error: message.error ?? null,
        dropped: message.dropped ?? false,
        lost: message.lost ?? null,
      });
      if (refusal !== null) surface.downloadRefusal = refusal;
    } catch (why) {
      report('a browser download could not be saved', why);
      surface.downloadRefusal = 'the download was not saved';
    } finally {
      bumpKeyboard();
    }
  }

  function wheel(event: WheelEvent): void {
    event.preventDefault();
    if (!holdsControl()) return;
    const { x, y } = point(event);
    // **The deltas are a scroll amount in the page's CSS pixels, not a
    // displacement on the picture**, so only the point is fitted: a wheel
    // tick scrolls the page as far whatever size the picture is drawn at.
    // **The wheel's own sign is the wire's**: a browser tab's WheelEvent
    // already carries the page's sign, so it crosses as it arrives.
    const gesture: BrowserInputEvent = {
      kind: 'wheel',
      x,
      y,
      delta_x: event.deltaX,
      delta_y: event.deltaY,
      modifiers: modifiers(event),
    };
    input(gesture);
  }

  function measure(): void {
    if (!pageEl) return;
    const box = pageEl.getBoundingClientRect();
    setRegion(
      { x: box.x, y: box.y, width: box.width, height: box.height },
      { width: window.innerWidth, height: window.innerHeight },
      window.devicePixelRatio || 1,
    );
  }

  /**
   * **A new open is a new surface identity.** The store mints a generation
   * per Open and drops a superseded answer; the mount of a fresh takeover
   * reports its page area once, even when the layout it measures is
   * unchanged (a retry, or a reopen at the same size).
   */
  $effect(() => {
    // **The bar's height moves the page area**: a row that grows over the
    // picture (the control changing hands) must be re-measured, or the page
    // area keeps the old top and the bar draws over the picture. The docked
    // ask deck moves the bottom edge the same way.
    void surface.barHeight;
    void surface.deckHeight;
    measure();
  });

  /**
   * **The measurement is taken again on the surface's own ask.** A transient
   * layout can move the box without resizing it and fire no ResizeObserver;
   * a link whose shell asks for a re-measure lands here and waits a frame so
   * the settled box is read.
   */
  function remeasure(): void {
    if (typeof requestAnimationFrame === 'undefined') {
      measure();
      return;
    }
    requestAnimationFrame(measure);
  }

  onMount(() => {
    const observer = typeof ResizeObserver === 'undefined' ? null : new ResizeObserver(measure);
    observer?.observe(pageEl);
    window.addEventListener('resize', measure);
    window.addEventListener('forge-surface-remeasure', remeasure);
    return () => {
      observer?.disconnect();
      window.removeEventListener('resize', measure);
      window.removeEventListener('forge-surface-remeasure', remeasure);
    };
  });

  onMount(() => {
    document.addEventListener('focusin', bumpKeyboard);
    document.addEventListener('focusout', bumpKeyboard);
    window.addEventListener('forge-page-focus', focusPagePane);
    // **The shell must not keep claiming chords while the page is not the
    // one with the keyboard**: a window blur, a pagehide or an unload drops
    // the claim, and a window focus asks again once the page is back.
    const lost = (): void => {
      clearKeyboardClaim();
    };
    window.addEventListener('blur', lost);
    window.addEventListener('pagehide', lost);
    window.addEventListener('beforeunload', lost);
    window.addEventListener('focus', bumpKeyboard);
    bumpKeyboard();
    return () => {
      document.removeEventListener('focusin', bumpKeyboard);
      document.removeEventListener('focusout', bumpKeyboard);
      window.removeEventListener('forge-page-focus', focusPagePane);
      window.removeEventListener('blur', lost);
      window.removeEventListener('pagehide', lost);
      window.removeEventListener('beforeunload', lost);
      window.removeEventListener('focus', bumpKeyboard);
      surface.pageKeys = false;
      if (sentKeyboard === true) sendKeyboard(false);
      sentKeyboard = null;
    };
  });

  onMount(() => {
    return platform().onBrowserChord((event) => {
      if (surface.phase !== 'live') return;
      runChord(event.chord, event.text);
    });
  });

  onMount(() => {
    const stop = connection.onMessage((message) => {
      if (message.kind === 'browser_file_dialog') {
        // **Only the controller viewing that tab answers**: the server sends
        // a chooser to the controller alone, and a stale frame for another
        // tab is not this surface's to cancel or pick for.
        if (!holdsControl() || message.tab !== surface.tab) return;
        latestDialog = { id: message.id, tab: message.tab };
        void answerFileDialog(message.id, message.multiple);
      } else if (message.kind === 'browser_download') {
        void saveBrowserDownload(message);
      }
    });
    return () => {
      stop();
    };
  });

  onMount(() => {
    // **The takeover takes the keyboard with it.** A composer focused on the
    // page behind keeps the software keyboard up in the WebView, and it
    // would sit over the page the person just opened.
    if (typeof document !== 'undefined' && document.activeElement instanceof HTMLElement) {
      document.activeElement.blur();
    }
    // **The takeover is the store's**: the open and the lower both go
    // through it, so full screen and the viewer follow one door each. Leaving
    // the page is the only case the store does not see, and this closes it -
    // **unless a newer MOUNT has taken the surface since**, which this
    // component's teardown must not close under it. A retry or a pick is not
    // a new mount and leaves this token current.
    const mine = claimSurfaceMount();
    return () => {
      // **An open file prompt goes with the surface**, whichever door closes
      // it: the prompt listens for this cancel and answers the server empty.
      window.dispatchEvent(new Event('forge-file-prompt-cancel'));
      if (surfaceMountIsCurrent(mine) && surface.phase !== 'closed') void closeSurface();
    };
  });
</script>

<div
  class="takeover"
  data-phase={surface.phase}
  style:top={`${surface.barHeight}px`}
  style:bottom={`${surface.deckHeight}px`}
>
  <div class="takeover-page" bind:this={pageEl} role="region" aria-label="the app's browser">
    {#if surface.phase === 'opening'}
      <p class="surface-tx">opening the browser…</p>
    {:else if surface.phase === 'failed'}
      <p class="surface-tx bad">{surface.reason}</p>
    {:else if painting}
      <canvas
        class="surface-canvas"
        bind:this={canvasEl}
        aria-label="the browser's page"
        onpointerdown={press}
        onpointermove={move}
        onpointerup={release}
        onpointercancel={cancel}
        onwheel={wheel}
      ></canvas>
      <!-- The keyboard and IME: invisible, focused while the page's own
           focused node is editable (or on a fine pointer), so its keys and
           composed text reach the page through this surface's input
           vocabulary. -->
      <input
        class="surface-ime"
        bind:this={imeEl}
        type="text"
        data-editor="nowhere"
        autocomplete="off"
        autocapitalize="off"
        spellcheck="false"
        aria-hidden="true"
        tabindex="-1"
        onbeforeinput={beforeinput}
        oninput={typed}
        oncompositionend={composed}
        onkeydown={keydown}
      />
    {/if}
    {#if surface.downloadRefusal !== null}
      <p class="surface-tx bad surface-refusal" role="status">{surface.downloadRefusal}</p>
    {/if}
  </div>
</div>
