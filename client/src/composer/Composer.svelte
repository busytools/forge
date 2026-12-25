<script lang="ts">
  import { tick, untrack } from 'svelte';

  import { echoes } from '../chat/echoes.svelte';
  import { copyToClipboard } from '../clipboard';
  import { pinnedRow } from '../chat/pinnedRow.svelte';
  import { runningAt } from '../chat/conversation';
  import { drawsSurface, navigateBrowser } from '../browser/link';
  import { closeSurface, openSurface, surface } from '../browser/surface.svelte';
  import { clearControlRefusal, closeTerminal, handOff } from '../terminal/surface.svelte';
  import { REFUSED_ANSWER } from '../handoff/ask';
  import Icon from '../components/Icon.svelte';
  import { ASK_MARKS } from './ask-mark';
  import { slotOf, subjectKey } from '../protocol';
  import { CONNECTION_DOWN } from '../refusals';
  import { variantOf } from '../session/apply';
  import { report } from '../socket';
  import { mintPromptId } from '../wire/ids';
  import type { SessionSlot } from '../wire/types';
  import { Boxes, COMPOSER_SURFACE, boxKey, type Box } from './box.svelte';
  import { noticeIdentity } from './landing';
  import type { PaletteBox, PaletteVoice } from './palette-voice';
  import { modalOpen } from '../modal';
  import AttachmentChip from './AttachmentChip.svelte';
  import Autocomplete from './Autocomplete.svelte';
  import TakeCard from './TakeCard.svelte';
  import DictateControl from './DictateControl.svelte';
  import VoiceControl from '../voice/control.svelte';
  import { pauseVoice } from '../voice/registry';
  import DictationPanel from './DictationPanel.svelte';
  import Dock from './Dock.svelte';
  import Field from './Field.svelte';
  import Hold from './Hold.svelte';
  import LiveRow from './LiveRow.svelte';
  import TakeoverBar from './TakeoverBar.svelte';
  import { LIST_ID, offer, rowId, type Sources } from './autocomplete';
  import { axesFor, deviceFor, rememberAxes, rememberDevice } from './dictation';
  import { activeEditor, focusOf, type Where } from './editors';
  import {
    bindPushToTalk,
    Dictation,
    OPEN_DRAWN_MS,
    openCapture,
    takeCounts,
    takePhase,
    takeSilenceLine,
    type TakeLine,
  } from './dictate.svelte';
  import { FORGE_COMMANDS, coreAnswers } from './forge-commands';
  import {
    blocked,
    composerState,
    draftEndingLine,
    handOffEndingLine,
    joined,
    noticeLine,
    pendingAsk,
    settingsWriteEndingLine,
    SIGN_IN_FALLBACK,
    vaultAskEndingLine,
    type ComposerProps,
  } from './view';
  import {
    advisoriesFrom,
    agentTypesFrom,
    filesFrom,
    machineInForce,
    resumeSessionsFrom,
  } from './wire';
  import { DEFAULT_AXES, type DictateAxes } from '../session/wire';

  /** How long a landed take's border holds its green beat, which the book states. */
  const BEAT_MS = 450;

  /**
   * What a send that never crossed leaves when it carried images.
   *
   * The pile offers the words back with a retry, and that retry is words
   * alone - so the reader is told the images did not go with it, rather than
   * finding out at the model's answer.
   */
  const IMAGES_STAY = {
    tone: 'bad',
    text: 'The images stay in the box; retrying from the pile sends the words alone.',
  };

  /**
   * The line a failed image-bearing press leaves, worded for what the pile
   * can retry: its retry sends the words, and an image-only press has none to
   * send, so the line must not promise a retry that cannot exist.
   */
  const imagesStay = (text: string): { tone: string; text: string } =>
    text === ''
      ? {
          tone: 'bad',
          text: 'The image stays in the box; there are no words for the pile to retry.',
        }
      : IMAGES_STAY;

  let {
    record,
    slot,
    connection,
    seat,
    refused,
    dictation,
    reading,
    voice,
    paletteOpen = false,
    onpalettevoice,
  }: ComposerProps = $props();

  /**
   * Every box this composer has opened, held for as long as it lives: leaving a
   * seat keeps its box and coming back hands the same one over.
   */
  const boxes = new Boxes();

  /**
   * The box for the seat showing now.
   *
   * The state is the SEAT's rather than this component's, because the page
   * hands this composer one seat's record after another and keeps it mounted
   * across the move. The reader's own words are held HERE rather than in the
   * field: the box morphs into the dock, so the field is unmounted while a
   * prompt is up, and a draft the field owned would go with it - the
   * input-loss defect this component's tests exist for.
   *
   * **A pointer this component moves, rather than a value derived from
   * `slot`**, for two reasons:
   *
   * - `Boxes` mints a seat's box on first use, and a derivation that resolved
   *   one would mint from inside a derivation - a write Svelte refuses with
   *   `state_unsafe_mutation` rather than drawing the box at all.
   * - The swap has to land before the effects that write to the box: the seat
   *   change and the record that belongs to it arrive in one flush, and a
   *   landing that record carries belongs to the seat being moved TO. That is
   *   an order rather than a position, which is why the move is in
   *   `$effect.pre` - a plain effect would be early only while it stayed
   *   declared above them.
   */
  // The seat being mounted on is the right initial value: the effect below
  // takes it from there, and this is the one read that is not a re-render.
  // svelte-ignore state_referenced_locally
  let box = $state.raw<Box>(boxes.of(boxKey(slot)));
  // The seat being left, so its voice switch can be turned off and forgotten.
  // A body swap is not a seat change, so this is the only place the switch is
  // dropped for a reader who moved.
  // svelte-ignore state_referenced_locally
  let previousSeat = $state.raw(boxKey(slot));
  $effect.pre(() => {
    const key = boxKey(slot);
    const next = boxes.of(key);
    if (untrack(() => box) !== next) box = next;
    const left = untrack(() => previousSeat);
    if (left !== key) {
      pauseVoice(left);
      // **Leaving a seat is the reader's move away from its ending line.**
      // The box it was drawn in is reset, so coming back does not meet a line
      // about something already read.
      boxes.held(left)?.moved();
      previousSeat = key;
    }
  });

  /**
   * Whether the record in hand is the shown seat's.
   *
   * The page keeps this composer mounted while it hands it one seat's record
   * after another, and between a switch and the new seat's first record what
   * it hands over is the seat being LEFT's - seconds, on a seat being read for
   * the first time. Everything a record WRITES is gated on this, because a
   * record's writes are the seat's own: a landing the left seat's record still
   * carries must not land in the box that just moved.
   */
  const owns = $derived(boxKey(record.slot) === boxKey(slot));

  /** The clock the beat's window is read against, which the close below moves. */
  let clock = $state(Date.now());
  /** The field, so focus can go back to it when the box returns. */
  let field = $state<HTMLElement | null>(null);
  /**
   * Whether the composer itself is taking the keyboard back.
   *
   * An ask standing down mounts the field again and this box focuses it, so
   * the focus that lands with an ending line is the line's own arrival rather
   * than the reader's next move - it must not take the line away in the same
   * frame it was drawn.
   */
  let refocusing = false;
  /**
   * The reader's next move in the field, which is what takes an ending line
   * away: a key or a focus there. The rule lives once, in {@link Box.moved},
   * so an ending kind added later gets the same lifetime without opting in.
   */
  $effect(() => {
    const node = field;
    if (node === null) return;
    const moved = (): void => {
      if (refocusing) return;
      box.moved();
    };
    // Keys go through the field's own handler as well; this one is the rule's,
    // and it runs for every key rather than only the ones the box answers.
    node.addEventListener('keydown', moved);
    node.addEventListener('focus', moved);
    return () => {
      node.removeEventListener('keydown', moved);
      node.removeEventListener('focus', moved);
    };
  });
  /**
   * The box the dictation panel hangs above.
   *
   * It is the input row rather than the whole surface: the running turn's strip
   * is a lane above this box, and its height moves with every turn - a panel
   * anchored to the surface rode it, and jumped at each turn's start and end.
   */
  let inputBox = $state<HTMLElement | null>(null);
  /** The mic, wherever the row gate has put it, so a started take can keep the caret on it. */
  let micEl = $state<HTMLElement | null>(null);
  /**
   * Whether the reader's last act was on the mic.
   *
   * Read once, when a take starts: the button is destroyed and rebuilt as the
   * gate moves it between rows, so "what had focus" cannot be asked of the DOM
   * after the fact - the element that had it is gone.
   */
  let fromMic = false;
  /**
   * The box the press came from, captured at the press and consumed when the
   * take begins. The destination is one of the dock, Slack's send-back box,
   * the vault send-back note, or the open palette: a press on any box's mic
   * is the reader asking for words there, not in the composer behind it.
   */
  let pressedFrom: 'dock' | 'feedback' | 'vault' | 'palette' | null = null;
  /** The palette's landing target, registered by the palette while it is open. */
  let paletteBox: PaletteBox | null = null;
  /** The line a failed attempt on the palette's mic left, drawn in the palette. */
  let paletteLine = $state<TakeLine | null>(null);
  /**
   * The record notice routed to the palette's own line, by identity while the
   * dialog is open: the composer's notice row behind the scrim stands down for
   * it, and the line falls there when the palette closes.
   */
  let paletteNotice = $state<string | null>(null);
  /**
   * The counts of the take this page last finished, kept while the record
   * still shows it transcribing.
   *
   * A local take ends at the release: it lets go of the reading while the
   * held device stays open for the next press, so its counts go with it -
   * but the record's take stays on screen through transcription, and the
   * line that says what it sent belongs there for as long as it does.
   */
  let wireDone = $state<{ seat: string; frames: number; bytes: number; elapsedMs: number } | null>(
    null,
  );

  /**
   * The axes and input this seat dictates with, which this client holds.
   *
   * The greeting carries what `forge.toml` set; a seat's own edits live on its
   * box, remembered on this machine, so a reload or a reconnect returns what
   * the reader chose rather than the config's value.
   */
  const defaults = $derived(connection.settings()?.dictate ?? DEFAULT_AXES);
  const seatAxes = $derived(box.axes ?? axesFor(boxKey(slot), defaults));
  const seatDevice = $derived(box.device ?? deviceFor(boxKey(slot)));

  function setAxes(next: DictateAxes): void {
    box.axes = next;
    rememberAxes(boxKey(slot), next);
  }

  function setDevice(next: string | null): void {
    box.device = next;
    rememberDevice(boxKey(slot), next);
  }

  /**
   * The box the last take was attempted on, which is where a line about one
   * it could not start is owed - the reader may have moved to another seat
   * while the microphone was opening.
   */
  let lineBox: Box | null = null;

  /**
   * The take this page has abandoned, by the seat it ran on and its generation
   * once known.
   *
   * A cancel ends a take at the core only when `dictate_ended` lands, and the
   * record keeps drawing it until then - so every surface and key path reads
   * the record take through {@link effectiveTake} rather than the raw record,
   * which masks this one without claiming a different take. Keyed to the take
   * rather than a page boolean: a foreign take on another seat, or a fresh
   * generation on this one, is never suppressed.
   */
  let cancelledTake = $state<{ seat: string; generation: number | null } | null>(null);
  /** The generation `dictate_started` named for the take this page began. */
  let startedTake: { seat: string; generation: number } | null = null;
  /**
   * The seat the local open in flight was made for, which is the seat a
   * cancel during opening belongs to.
   */
  let localTakeSeat: string | null = null;

  /**
   * The take this page owns.
   *
   * One, not one per seat: the microphone is the client's own, so the box's
   * own mic and the dock's words row drive this same take - a second press
   * anywhere is refused by name, and a take pressed from another view of the
   * same seat is refused by the server, one live take per connection.
   */
  const dictate = new Dictation({
    connection: () => connection,
    seat: () => untrack(() => slot),
    surface: COMPOSER_SURFACE,
    // **A cancelled take is not shown**: the mic and the key read it as over,
    // so a press starts a fresh take rather than finishing the abandoned one.
    shown: () => effectiveTake !== null,
    options: () => untrack(() => seatAxes),
    device: () => deviceFor(boxKey(untrack(() => slot))),
    capture: openCapture,
    onStart: () => {
      const key = boxKey(untrack(() => slot));
      const target = boxes.of(key);
      lineBox = target;
      localTakeSeat = key;
      startedTake = null;
      target.dictateLine = null;
      target.vaultLine = false;
      barRefused = null;
      // **A fresh take is not the one the reader abandoned**: the record it
      // starts over may still carry the cancelled take's row. A mark whose
      // generation is known stays - it keeps that old row masked while the
      // new open runs, and the fresh generation will never match it - while
      // an abandoned open that never learned its take has nothing left to
      // mask.
      if (cancelledTake !== null && cancelledTake.generation === null) cancelledTake = null;
      // **The arm is set where the take truly begins** - this page's own
      // capture, at the press - with the notice the record was already showing
      // when it did, which the memory skips rather than spending the arm on.
      // Where the words go is captured per take, at this same instant - every
      // press reaches here with no take showing, so a guard remembering an
      // earlier capture could only inherit the wrong destination.
      target.landing.arm(
        boxKey(untrack(() => slot)),
        untrack(() => composer.notice),
      );
      const from = pressedFrom;
      pressedFrom = null;
      // Where the words go is where the take began: a press names its box; a key
      // press has no press to name one, so the open palette owns it, then the
      // dock, then the send-back note holding the caret, else the composer draft.
      const inPalette = untrack(() => paletteOpen);
      const inFeedback = untrack(() => target.feedbackOpen && activeEditor() === 'feedback');
      const inVault = untrack(() => target.vaultOpen && activeEditor() === 'feedback');
      target.tookFrom =
        from === 'feedback'
          ? 'feedback'
          : from === 'vault'
            ? 'vault'
            : from === 'palette'
              ? 'palette'
              : from === 'dock'
                ? 'dock'
                : inPalette
                  ? 'palette'
                  : untrack(() => toDock())
                    ? 'dock'
                    : inFeedback
                      ? 'feedback'
                      : inVault
                        ? 'vault'
                        : 'composer';
      if (target.tookFrom === 'palette') {
        paletteLine = null;
        // **`paletteNotice` stays** until the record's own notice turns null
        // or changes identity: the old line is still on the record until
        // `dictate_started`, and the identity check in `notice` keeps it
        // behind the scrim while the new take opens.
      }
    },
    // **The take's own start frame names its generation before the record
    // may ever draw the take** (a busy seat's first whole read has not
    // landed): the box that armed keeps it, so a carried re-hand still
    // proves itself this page's. **And a cancel recorded while the capture
    // was opening binds the generation here too**: the start frame is what
    // names the take the reader abandoned.
    onStarted: (seat, generation) => {
      const key = boxKey(seat);
      lineBox?.landing.noteTake(key, generation);
      startedTake = { seat: key, generation };
      if (
        cancelledTake !== null &&
        cancelledTake.seat === key &&
        cancelledTake.generation === null
      ) {
        cancelledTake = { seat: key, generation };
      }
    },
    // **A capture the socket drops takes its arm with it**: no notice will
    // spend it, and the stored proof is the reload path, not this session's.
    // The destination mark goes too: a mark left behind would let another
    // caller's record take draw in the box this dropped take began on.
    onDropped: () => {
      lineBox?.landing.drop();
      if (lineBox !== null) lineBox.tookFrom = null;
      startedTake = null;
      if (
        cancelledTake !== null &&
        localTakeSeat !== null &&
        cancelledTake.seat === localTakeSeat
      ) {
        cancelledTake = null;
      }
    },
    onLine: (line) => {
      const target = lineBox ?? box;
      // A take the palette could not start names itself there, not in the
      // composer's notice behind the open dialog.
      if (untrack(() => target.tookFrom) === 'palette') paletteLine = line;
      else {
        target.dictateLine = line;
        // A failure owed by the vault send-back box goes with its prompt.
        target.vaultLine = untrack(() => target.tookFrom) === 'vault';
      }
      // **The take ended on its line**, so the destination mark goes with it.
      target.tookFrom = null;
      // **A line is the take's FAILURE**: a capture that never opened draws
      // one, and no landing is coming to consume the arm - so it goes with
      // the line rather than standing for whatever notice lands next.
      target.landing.drop();
      startedTake = null;
      // **Only an abandoned open that never learned its take has nothing left
      // to mask**: a failed fresh capture must not unmask an older cancelled
      // record row whose generation is known.
      if (
        cancelledTake !== null &&
        cancelledTake.generation === null &&
        localTakeSeat !== null &&
        cancelledTake.seat === localTakeSeat
      ) {
        cancelledTake = null;
      }
    },
    onRefused: (line) => {
      if (pressedFrom === 'palette' || (pressedFrom === null && paletteOpen)) {
        paletteLine = line;
      } else {
        box.dictateLine = line;
        // A refused press made at the vault note is the vault's line too.
        box.vaultLine =
          pressedFrom === 'vault' ||
          (pressedFrom === null && box.vaultOpen && activeEditor() === 'feedback');
      }
    },
    onEnded: (counts) => {
      wireDone = counts;
      startedTake = null;
    },
  });

  const composer = $derived(composerState(record));
  /** The seat the record in hand belongs to, which is the take's own seat. */
  const recordSeat = $derived(boxKey(record.slot));
  /**
   * Whether the record's take is the one this page abandoned.
   *
   * **Matched by take, not by the page**: the cancelled seat must be the one
   * the record belongs to, and when both sides know a generation the numbers
   * must agree - so a different take on another seat, or a fresh generation
   * on this one, is never masked. A generation the open never learned (the
   * cancel landed before `dictate_started`) leaves the seat's record take
   * treated as the cancelled one until the record clears it.
   */
  const takeIsCancelled = $derived.by(() => {
    const cancelled = cancelledTake;
    const take = composer.take;
    if (cancelled === null || take === null) return false;
    if (cancelled.seat !== recordSeat) return false;
    const generation = take.generation;
    if (
      cancelled.generation !== null &&
      generation !== undefined &&
      cancelled.generation !== generation
    ) {
      return false;
    }
    return true;
  });
  /**
   * The record's take as every surface reads it: a cancelled take stays
   * masked until the core's own end clears it from the record, so no card,
   * ring, row, mic or key path still treats it as running.
   */
  const effectiveTake = $derived(takeIsCancelled ? null : composer.take);
  /**
   * Whether a take is live enough to claim Escape: this page's own capture, or
   * the record's take unless this page has already abandoned it.
   */
  const liveTake = $derived(dictate.opening || dictate.take !== null || effectiveTake !== null);
  // **The cancelled identity clears when its take has left the record**, and
  // a known-different generation on the cancelled seat clears it at once
  // rather than letting a stale mark suppress it. Away from the cancelled
  // seat the mark stays for the return - another seat's take can never be
  // suppressed by it - because the record in hand cannot say whether that
  // seat's take is still running.
  $effect(() => {
    const cancelled = cancelledTake;
    if (cancelled === null) return;
    // **A record still handed over from the seat being left owns nothing of
    // the shown seat's**: only the shown seat's own record can clear a mark.
    if (!owns) return;
    const shown = boxKey(slot);
    const take = composer.take;
    if (take !== null) {
      // **Another seat's take never clears this mark**: it cannot be
      // suppressed by the mark, and the mark must survive the visit for the
      // return.
      if (cancelled.seat !== shown) return;
      const generation = take.generation;
      if (
        cancelled.generation !== null &&
        generation !== undefined &&
        generation !== cancelled.generation
      ) {
        cancelledTake = null;
      }
      return;
    }
    if (shown !== cancelled.seat) return;
    const local = dictate.take;
    if (local !== null && boxKey(local.seat) === cancelled.seat) return;
    if (dictate.opening && localTakeSeat === cancelled.seat) return;
    cancelledTake = null;
  });
  /** This seat's own key, which is what the pinned-row store is read under. */
  const seatKey = $derived(subjectKey({ session: slot }));
  // A prompt only the shown seat's record may put up: answering the seat being
  // left's prompt through this composer would dispatch it as the seat moved to.
  const ask = $derived(owns ? pendingAsk(record) : null);
  /** Whether the landed beat's window is still open. */
  const beat = $derived(box.beatAt !== null && clock - box.beatAt < BEAT_MS);

  /**
   * The counts the row draws: the live take's while this page holds one, and
   * the finished take's while the record still shows it transcribing.
   *
   * Keyed on the seat both ways, because the take is not: counts this page
   * produced on one seat are no reading of a take the shown row is drawing.
   * A take this page never captured has none at all - the count belongs to
   * the producer of the frames, and this page is the only producer here.
   */
  const wire = $derived.by(() => {
    const shown = boxKey(slot);
    if (dictate.take !== null) return takeCounts(dictate, slot);
    if (wireDone === null || wireDone.seat !== shown || effectiveTake === null) return null;
    // No pace past the release: the line's live reading belongs to a take
    // that is still producing. The levels go with them - the section bar holds
    // the graph's slot while a take transcribes.
    return {
      frames: wireDone.frames,
      bytes: wireDone.bytes,
      rate: null,
      dbfs: [],
      elapsedMs: wireDone.elapsedMs,
    };
  });

  /**
   * What the ring is doing: one state rather than three that can overlap.
   *
   * **This page's own take first.** A record still showing the PREVIOUS take
   * transcribing outlives it - it is the record's, not this page's - so on the
   * next press it would paint the new take's first moment blue and then snap
   * to orange, which is the glitch the maintainer named in the look ("the color changes,
   * and then goes back to orange"). A take this page holds, or one it is
   * opening, is what the band is about; another view's take is what the record
   * has. The landed beat reaches it only when no take does.
   */
  const ring = $derived.by(() => {
    // The capture being opened, before there is a take to record: the band
    // says "working" without claiming to hear anything, and without writing a
    // line into the composer - a line that came with the press moved the
    // composer under the reader's hands (the maintainer, in the #2159 look).
    if (openingShown) return 'load';
    if (dictate.take !== null) return 'rec';
    if (effectiveTake !== null) return effectiveTake.phase === 'recording' ? 'rec' : 'tr';
    return beat ? 'done' : null;
  });

  /** Whether the open has lasted long enough to draw on the band; the wait
   *  itself is {@link OPEN_DRAWN_MS}, shared with the takeover bar's line. */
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

  // The row's phase, read the way every box that draws a take row reads it.
  const rowPhase = $derived(takePhase(dictate, effectiveTake, slot));
  /**
   * The take the composer's own row draws: a take that belongs to the open
   * palette draws its card there, not in the field behind the dialog.
   */
  const fieldPhase = $derived(paletteOpen && box.tookFrom === 'palette' ? null : rowPhase);
  /**
   * What the send-back rows draw: the page's take phase, or `ready` once the
   * open for the box pressed has run long enough to show - the press
   * registered before any capture or record frame exists. The composer's own
   * row keeps `fieldPhase` and draws no card during an open.
   */
  const sendPhase = $derived(
    rowPhase ??
      (openingShown &&
      dictate.opening &&
      (lineBox ?? box) === box &&
      (box.tookFrom === 'feedback' || box.tookFrom === 'vault')
        ? 'ready'
        : null),
  );
  /**
   * What the take line says when the device is feeding this capture nothing,
   * or `null`. It rides the take's own row rather than the notice above the
   * box, which stands down while the record shows a take.
   */
  const silentLine = $derived(takeSilenceLine(dictate, slot)?.text ?? null);

  /** Whether the dock has its own box open, which is what makes it a destination. */
  let dockOpen = $state(false);

  /**
   * The prompt the dock draws, which is the one the seat is parked on - unless
   * this composer has answered a held draft or hand-off.
   *
   * A question's answer clears the ask with an update of its own. A draft's or
   * a hand-off's leaves the core's registry, and the stand-down that says so is
   * a round trip away - so the mark stands the dock down from the click until
   * the update lands, and a refusal brings it back with the reason. That last
   * clause is the draft's own path: a hand-off's refusal is drawn as the ended
   * line where its dock stood, so it never raises the dock back.
   *
   * **A vault call is never stood down by the mark.** The 2026-12-01
   * incident: a press marked the card answered while its frame never reached
   * the socket, so the card vanished and the call stayed parked with nothing
   * on screen saying so. The vault card stays - marked answered once the
   * frame crossed, so it draws the wait and takes no second answer - until
   * the seat's pending read drops the ask, which is the only confirmation
   * that the answer landed.
   */
  const dockAsk = $derived(
    ask !== null &&
      !(
        (ask.kind === 'slack_draft' ||
          ask.kind === 'browser_hand_off' ||
          ask.kind === 'settings_write') &&
        box.answered === ask.request.id &&
        box.refusal === null
      )
      ? ask
      : null,
  );

  const blocker = $derived(
    blocked(seat, composer, box.sent, slot.label === 'orchestrator', dockAsk !== null, reading),
  );
  // Something to send: the reader's words, or an image pasted beside them -
  // and **not while a paste is still being read**. The send control stands
  // down until the bytes land, rather than sitting enabled over a press that
  // would be swallowed.
  const filled = $derived(
    (box.draft.trim() !== '' || box.attachments.some((image) => image.state === 'ready')) &&
      !box.attachments.some((image) => image.state === 'reading'),
  );

  /**
   * The ask, said on the live row while it holds the body: its kind, the mark
   * it wears there, and the tone of something the reader owes an answer.
   *
   * **Not while a blocked line holds it.** The blocker outranks the ask, so a
   * chip for an ask the body is not showing would be a door onto nothing.
   */
  const askChip = $derived.by(() => {
    const held = blocker === null ? dockAsk : null;
    if (held === null) return null;
    if (held.kind === 'question') {
      return {
        mark: ASK_MARKS[held.kind],
        label: `question ${String(held.request.index + 1)} of ${String(held.request.total)}`,
        tone: 'att' as const,
      };
    }
    if (held.kind === 'permission') {
      return { mark: ASK_MARKS[held.kind], label: 'approval', tone: 'att' as const };
    }
    if (held.kind === 'slack_draft') {
      return {
        mark: ASK_MARKS[held.kind],
        label: `${held.request.operation} waiting`,
        tone: 'att' as const,
      };
    }
    if (held.kind === 'document_hand_off') {
      return { mark: ASK_MARKS[held.kind], label: 'document waiting', tone: 'att' as const };
    }
    if (held.kind === 'settings_write') {
      return { mark: ASK_MARKS[held.kind], label: 'config write waiting', tone: 'att' as const };
    }
    if (held.kind === 'terminal_hand_off') {
      return { mark: ASK_MARKS[held.kind], label: 'terminal waiting', tone: 'att' as const };
    }
    if (held.kind === 'vault' || held.kind === 'vault_batch') {
      return { mark: ASK_MARKS[held.kind], label: 'vault waiting', tone: 'att' as const };
    }
    return { mark: ASK_MARKS['browser_hand_off'], label: 'browser waiting', tone: 'att' as const };
  });

  /**
   * The reader's draft, as the live row's chip: how many lines they have
   * written. Only while an ask holds the body - with the field in the body the
   * words are already on screen, and a chip saying so would be a second copy
   * of the row.
   */
  const draftChip = $derived(
    blocker === null && dockAsk !== null && !box.draftOpen && box.draft.trim() !== ''
      ? { lines: box.draft.split('\n').length }
      : null,
  );

  /** Swap the body for the reader's draft, with the caret in it. */
  function swapToDraft(): void {
    if (dockAsk === null || blocker !== null) return;
    box.draftOpen = true;
    void tick().then(() => field?.focus({ preventScroll: true }));
  }

  /** Give the body back to the ask; the dock's own effect takes the keyboard. */
  function swapToAsk(): void {
    box.draftOpen = false;
  }

  // **The swap belongs to the ask that offered it.** A new prompt, or none,
  // is the field's body again; a flag left standing would hide the next ask
  // behind a draft the reader was typing for the one before. **Remembered by
  // its key**, because the record is replaced on every frame and the prompt
  // object with it: keyed on the object, the swap cleared under the reader's
  // caret on the next frame.
  let swapKey: string | null = null;
  $effect(() => {
    const key = ownKeyOf(dockAsk);
    if (key === swapKey) return;
    swapKey = key;
    box.draftOpen = false;
  });

  /**
   * What the table needs to say which box holds the keyboard.
   *
   * This is the session route's box, so the connect screen's is never up beside
   * it - and this one is not drawn at all while a prompt has the slot, because
   * the dock morphs it.
   */
  const where = $derived({
    editor: 'composer',
    remember: 'composer',
    pending: dockAsk !== null && !box.draftOpen,
    composerPresent: dockAsk === null || box.draftOpen,
    dockPresent: dockOpen && !box.draftOpen,
  } satisfies Where);

  /**
   * What the palette's search box reads off this page's one dictation: the same
   * take the box and the dock drive, its card's readings and its landing. One
   * stable object with getters, so the palette reads the live take move.
   */
  const paletteVoice = {
    dictate,
    get offered() {
      return dictation && blocker === null;
    },
    get active() {
      return (lineBox ?? box).tookFrom === 'palette';
    },
    get take() {
      return effectiveTake;
    },
    get phase() {
      const owner = lineBox ?? box;
      if (owner.tookFrom !== 'palette') return null;
      if (rowPhase !== null) return rowPhase;
      // **The press registers before the record draws anything**: once the
      // open has run long enough to show, the palette's pin draws the card in
      // its ready phase, with no record take and no counts yet.
      return openingShown && dictate.opening && owner === box ? 'ready' : null;
    },
    get wire() {
      return wire;
    },
    get silent() {
      return silentLine;
    },
    get line() {
      return paletteLine;
    },
    press: () => {
      pressedFrom = 'palette';
    },
    cancel: dropTake,
    closed: () => {
      paletteLine = null;
      paletteNotice = null;
      // **The take belongs to the box it began on, not the box showing now**:
      // choosing another seat swaps the composer's box before this effect
      // runs, so reading the current box would leave the palette's take
      // running on the seat the reader left.
      const owner = lineBox ?? box;
      if (owner.tookFrom !== 'palette') return;
      const live = dictate.take;
      // A box that goes takes a live take with it; a submitted take is the
      // reader's and lands in the draft instead.
      if (dictate.opening || (live !== null && !live.submitted)) dropTake();
      owner.tookFrom = null;
    },
    dismiss: () => {
      paletteLine = null;
    },
    register: (target: PaletteBox) => {
      paletteBox = target;
      return () => {
        if (paletteBox === target) paletteBox = null;
      };
    },
  } satisfies PaletteVoice;

  // The palette reads this page's take through the object above, handed to the
  // page that mounts both (Session) for as long as this composer lives.
  $effect(() => {
    if (onpalettevoice === undefined) return;
    onpalettevoice(paletteVoice);
    return () => {
      onpalettevoice(null);
    };
  });

  /**
   * Whether this seat has a turn to stop.
   *
   * Read from the header rather than from anything this composer sent, because
   * a turn started anywhere - another page, a cron, a delivery - is the same
   * turn to stop, and the core is the one that knows it is running.
   */
  const running = $derived(record.header.turn_in_flight);
  // The engine's notice, or what became of a draft that left this box - the
  // dock's own stand-down, said in the row the dock leaves behind. What the
  // cut row needs to know - whether THIS box took the notice's words - is the
  // landing memory's own answer.
  const notice = $derived(
    owns
      ? (box.sendLine ??
          box.pasteLine ??
          box.dictateLine ??
          // **A palette take's line draws under the palette pin, not in the
          // composer notice behind the scrim**; it falls into the composer
          // notice when the palette closes.
          (paletteOpen &&
          paletteNotice !== null &&
          composer.notice !== null &&
          paletteNotice === noticeIdentity(composer.notice)
            ? null
            : // **The words this DRAFT took, not the arm.** A row that read the
              // arm appeared on the bare press - nothing had landed, the record
              // still carried the previous notice - and left a 21px row growing
              // and shrinking the box on every Cmd press (measured live,
              // 2026-10-15). `box.landed` is the same memory, reactive, set where
              // the words went into this draft.
              noticeLine(
                composer.notice,
                composer.notice !== null && box.landed === noticeIdentity(composer.notice),
              )) ??
          box.ended)
      : null,
  );
  const line = $derived(notice !== null && box.dismissed === notice.text ? null : notice);
  /** What the takeover bar's line says: the same seat line, dismissed by the
   *  same typing - the bar's field is the row that typing goes into. */
  const takeoverLine = $derived(
    box.dictateLine !== null && box.dismissed === box.dictateLine.text ? null : box.dictateLine,
  );

  /**
   * The draft this box is drawing, remembered so a stand-down can tell THIS
   * draft from the next one: the record has already dropped it from
   * `pending_asks` by the time the update is read.
   */
  $effect(() => {
    const held = ask;
    if (held === null || held.kind !== 'slack_draft') return;
    const id = held.request.id;
    // **The same draft re-handed is not a new one.** The record is replaced
    // on every frame and on the session poll, and the `ask` object with it;
    // clearing on that replacement erased a send-back's sending line inside
    // the press-to-resolution window. Only a different draft starts blank.
    if (box.shownDraft === id) return;
    box.shownDraft = id;
    box.ended = null;
  });

  /**
   * The hand-off this box is drawing, remembered on the draft's own terms:
   * the record has already dropped it from `pending_asks` by the time the
   * resolved update is read.
   */
  $effect(() => {
    const held = ask;
    if (held !== null && held.kind === 'browser_hand_off') {
      box.shownHandOff = held.request.id;
      box.ended = null;
    }
  });

  /** The hand-off this page last drew, so its ending can be told from its absence. */
  let drawnHandOff: string | null = null;
  /** The terminal ask currently on the shared store, so a record re-read of
   *  the same ask keeps its in-flight send and its failure line. */
  let terminalShown: string | null = null;
  /** The terminal ask an answer is crossing for, so a second press sends
   *  nothing and a failure can be retried. */
  let terminalAnsweredFor: string | null = null;
  /** The terminal ask and the exact note that already crossed as
   *  `prompt_under`, so a retry after a failed ending sends only the ending
   *  while the note still matches; edited words cross as a fresh prompt. */
  let terminalPromptSent: { id: string; text: string } | null = null;

  /**
   * Answer one terminal hand-off: the note goes as a prompt before the
   * ending, so the session reads it beside the answer. A failed dispatch
   * leaves the surface and ask up, the line above the note row, and the
   * note's words in the terminal's own field. The note crosses once per ask:
   * a retry after the ending failed sends only the ending.
   */
  async function terminalAnswer(
    id: string,
    ending: 'done' | 'not_now' | 'feedback',
    text: string,
  ): Promise<void> {
    const current = handOff.current;
    if (current === null || current.id !== id) return;
    if (current.sending || terminalAnsweredFor === id) return;
    const trimmed = text.trim();
    terminalAnsweredFor = id;
    current.sending = true;
    try {
      const promptSent =
        terminalPromptSent !== null &&
        terminalPromptSent.id === id &&
        terminalPromptSent.text === trimmed;
      if (trimmed !== '' && !promptSent) {
        const uuid = mintPromptId();
        echoes.remember(boxKey(slot), uuid);
        await connection.dispatch(
          { prompt_under: { key: slot, text: trimmed, attachments: [], uuid, source: 'you' } },
          slot,
        );
        terminalPromptSent = { id, text: trimmed };
      }
      await connection.dispatch(
        {
          respond_terminal_hand_off: {
            key: slot,
            id,
            answer: {
              ending: { type: ending },
              source: ending === 'feedback' ? 'feedback' : 'takeover',
            },
          },
        },
        slot,
      );
    } catch (error) {
      if (terminalAnsweredFor === id) terminalAnsweredFor = null;
      const held = handOff.current;
      if (held !== null && held.id === id) {
        held.line = REFUSED_ANSWER;
        held.sending = false;
      }
      report('the answer was not sent', error);
      return;
    }
    // A different ask replaced this one while the answer crossed; the ending
    // already landed, and only this one's surface comes down.
    if (handOff.current !== null && handOff.current.id !== id) return;
    remember(id);
    void closeTerminal();
  }

  /**
   * **The raised terminal's bar and deck carry the answer.** The dock is
   * behind the surface while it is up, so a parked terminal hand-off with no
   * reachable answer would hold the session for ever; the surface reads this
   * and draws the shared bar and deck.
   */
  $effect(() => {
    const held = ask;
    if (held !== null && held.kind === 'terminal_hand_off') {
      const id = held.request.id;
      drawnHandOff = id;
      if (terminalShown !== id) {
        terminalShown = id;
        terminalAnsweredFor = null;
        terminalPromptSent = null;
        handOff.current = {
          id,
          reason: held.request.reason,
          terminal: held.request.terminal,
          line: null,
          sending: false,
          respond: (ending, text = '') => {
            void terminalAnswer(id, ending, text);
          },
        };
      } else {
        const current = untrack(() => handOff.current);
        if (current !== null && current.id === id) {
          current.reason = held.request.reason;
          current.terminal = held.request.terminal;
        } else {
          handOff.current = {
            id,
            reason: held.request.reason,
            terminal: held.request.terminal,
            line: null,
            sending: false,
            respond: (ending, text = '') => {
              void terminalAnswer(id, ending, text);
            },
          };
        }
      }
    } else {
      // **The ask leaving the record is its ending**: whatever the bar drew
      // for it - a take's refusal included - stops being true.
      if (drawnHandOff !== null) {
        drawnHandOff = null;
        clearControlRefusal();
      }
      terminalShown = null;
      terminalAnsweredFor = null;
      terminalPromptSent = null;
      handOff.current = null;
    }
  });

  /**
   * The held configuration write this box is drawing, remembered on the
   * draft's own terms: the record drops it from `pending_asks` on the same
   * update that says it ended.
   */
  $effect(() => {
    const held = ask;
    if (held !== null && held.kind === 'settings_write') {
      box.shownWrite = held.request.id;
      box.ended = null;
    }
  });

  /**
   * The held vault call this box is drawing, on the write's own terms: the
   * record drops it from `pending_asks` on the same update that says it ended.
   */
  $effect(() => {
    const held = ask;
    if (held !== null && (held.kind === 'vault' || held.kind === 'vault_batch')) {
      box.shownVault = held.request.id;
      box.ended = null;
    }
  });

  /**
   * A held write leaving the core, read on the draft's own terms: the ending
   * rides the update alone, and it is what tells a reader who did not answer
   * it what happened.
   */
  $effect(() => {
    return connection.onMessage((message) => {
      if (message.kind !== 'update') return;
      const [name, payload] = variantOf(message.update);
      if (name !== 'settings_write_resolved') return;
      const at = slotOf(message.update);
      if (at === null) return;
      const held = boxes.held(boxKey(at));
      if (held === undefined) return;
      const id = typeof payload['id'] === 'string' ? payload['id'] : null;
      if (id === null || id !== held.shownWrite) return;
      if (held.answered === id) return;
      held.ended = settingsWriteEndingLine(payload['ending']);
    });
  });

  /**
   * A held vault call leaving the core, read on the same terms: the ending
   * rides the update alone, so a reader who did not answer it is told what
   * became of the card they were looking at.
   */
  $effect(() => {
    return connection.onMessage((message) => {
      if (message.kind !== 'update') return;
      const [name, payload] = variantOf(message.update);
      if (name !== 'vault_ask_resolved') return;
      const at = slotOf(message.update);
      if (at === null) return;
      const held = boxes.held(boxKey(at));
      if (held === undefined) return;
      const id = typeof payload['id'] === 'string' ? payload['id'] : null;
      if (id === null || id !== held.shownVault) return;
      // The reader's own answer: the sending line goes with the settled call,
      // and the ending would only repeat the click - **except `abandoned`,
      // which is not a repeat.** An abandoned ending says the answer did not
      // land and nothing ran, which is exactly what the reader who pressed
      // it needs told; every other ending only names what they chose.
      // **An answer this box sent counts as the reader's even when its
      // crossing was never confirmed**: a timed-out answer that lands later
      // is not another view's.
      const ending = payload['ending'];
      const own = held.answered === id || held.attemptedVault === id;
      if (held.attemptedVault === id) held.attemptedVault = null;
      if (own && ending !== 'abandoned') {
        held.ended = null;
        return;
      }
      held.ended = vaultAskEndingLine(ending);
    });
  });

  /**
   * **A connection that leaves `open` unmarks every vault answer.** The
   * transport answers only its own acceptance - once the socket took the
   * frame - so a link that dies in between can leave a card marked answered
   * while the ask is still parked.
   * The ask is then re-listed by the next pending read with every verb inert
   * and no way back but a route remount. **Every held box, not only the one
   * on screen**: the reader may have switched seats with the call parked, and
   * the mark lives on the box it was made in. Dropping it lets the next read
   * decide - ask gone means the answer landed, ask still parked means the
   * card is live and answerable again.
   */
  $effect(() => {
    return connection.onStatus((status) => {
      if (status === 'open') return;
      boxes.clearVaultAnswers();
    });
  });

  /**
   * A held draft leaving the core, which no record field carries.
   *
   * Applying the update drops the draft from `pending_asks`; the ENDING rides
   * the update alone, and it is what tells this reader what happened to a dock
   * they did not answer. The update is read here for the same reason the
   * conversation reads its own frames: nothing else draws it.
   *
   * It is recorded into the box for the update's OWN seat rather than the one
   * on screen: a reader looking elsewhere still meets the line when they come
   * back, and a seat nothing has drawn has no dock whose loss needs saying.
   */
  $effect(() => {
    return connection.onMessage((message) => {
      if (message.kind !== 'update') return;
      const [name, payload] = variantOf(message.update);
      if (name !== 'slack_draft_resolved') return;
      const at = slotOf(message.update);
      if (at === null) return;
      const held = boxes.held(boxKey(at));
      if (held === undefined) return;
      const id = typeof payload['id'] === 'string' ? payload['id'] : null;
      if (id === null || id !== held.shownDraft) return;
      // The reader's own answer, taken or not: the refusal that follows says
      // so when it is not, and the ending would only repeat the click. A
      // send-back's sending line is not an ending, so it goes with the draft
      // it was drawn for.
      if (held.answered === id) {
        held.ended = null;
        return;
      }
      held.ended = draftEndingLine(payload['ending']);
    });
  });

  /** Whether the takeover was closed at the last run; the blur is on OPEN. */
  let surfaceWasClosed = true;

  /**
   * **Opening the takeover gives the keyboard to the page, not the hidden
   * composer.** The page's canvas takes the keyboard on attach; this
   * clears any DOM focus the composer still holds, so a keystroke cannot
   * land in a draft nobody can see. A later phase change (a failure, a
   * retry) leaves the bar's own field alone. **The bar is a sibling of
   * `.surf`, not part of it**, so the focus it takes on open survives here.
   */
  $effect(() => {
    const open = surface.phase !== 'closed';
    if (open && surfaceWasClosed) {
      const active = document.activeElement;
      if (active instanceof HTMLElement && active.closest('.surf') !== null) {
        active.blur();
      }
    }
    surfaceWasClosed = !open;
  });

  /**
   * **A takeover is one seat's page.** Leaving that seat lowers it - the chat
   * comes back with this seat's own card, and the browser keeps running for
   * the seat that raised it. A page left up over a seat it does not belong to
   * is how a parked ask ended up hidden behind a browser it never named
   * (live, 2026-10-28: the ask drawn, its card covered, its answers on the
   * bar).
   */
  $effect(() => {
    // Only a page coming up or up is this seat's to lower; a failed one has
    // had its lower already, and asking again earns a second refusal.
    if (surface.phase !== 'opening' && surface.phase !== 'live') return;
    if (surface.seat === null || boxKey(surface.seat) === boxKey(slot)) return;
    void closeSurface();
  });

  /**
   * A held hand-off leaving the core, the draft's own twin: the dock vanishes
   * with the update that drops it, and the ENDING is what tells this reader
   * what became of a hand-off they did not answer.
   */
  $effect(() => {
    return connection.onMessage((message) => {
      if (message.kind !== 'update') return;
      const [name, payload] = variantOf(message.update);
      if (name !== 'browser_hand_off_resolved') return;
      const at = slotOf(message.update);
      if (at === null) return;
      const held = boxes.held(boxKey(at));
      if (held === undefined) return;
      const id = typeof payload['id'] === 'string' ? payload['id'] : null;
      if (id === null || id !== held.shownHandOff) return;
      // The reader's own answer: the ending would only repeat the click.
      if (held.answered === id) return;
      held.ended = handOffEndingLine(payload['answer']);
      // **A takeover another view's answer leaves raised comes down here.**
      // The local Done lowers its own; an answer from another view never
      // touches this page. Through the store, so the page's phase follows
      // the close instead of staying live over a closed surface.
      void closeSurface(null, at);
    });
  });

  /**
   * **The core's cancelled end is the take's own signal**, and the arm and the
   * destination mark go with it: nothing lands for that take, so either left
   * standing would let another caller's record take draw in the palette or
   * send-back card. Read from the take's own frame rather than inferred from
   * the record: another surface can end the armed take as cancelled with no
   * local take drawing here.
   */
  $effect(() => {
    return connection.onMessage((message) => {
      if (message.kind !== 'update') return;
      const [name, payload] = variantOf(message.update);
      if (name !== 'dictate_ended') return;
      // The same slot narrowing Share and take.ts use: a key that is not a
      // slot names no seat of ours, so no comparison is guessed from it.
      const at = slotOf(message.update);
      if (at === null) return;
      const surface = payload['surface'];
      if (surface !== undefined && surface !== null && surface !== COMPOSER_SURFACE) return;
      const outcome = payload['outcome'];
      const cancelled =
        outcome === 'cancelled' ||
        (typeof outcome === 'object' && outcome !== null && 'cancelled' in outcome);
      if (!cancelled) return;
      const raw = payload['generation'];
      const generation = typeof raw === 'number' ? raw : null;
      const key = boxKey(at);
      // **A frame for an older take on a seat this page is capturing now is
      // stale**: the fresh take's landing arm must survive it, and the
      // destination mark and cancel mark are the fresh take's, not the old
      // one's. A fresh open whose start frame has not named its take yet has
      // no generation, so a frame arriving while it owns the seat is skipped;
      // once started, only that take's generation is accepted.
      const localLive =
        (dictate.opening && localTakeSeat === key) ||
        (dictate.take !== null && boxKey(dictate.take.seat) === key);
      const localGen =
        startedTake !== null && startedTake.seat === key ? startedTake.generation : null;
      if (localLive) {
        if (localGen === null || generation !== localGen) return;
      }
      const held = boxes.held(key);
      held?.landing.cancelled(key, generation);
      // **Only a take that leaves nothing behind disarms the destination
      // mark.** An open in flight has not started a take yet, and a record
      // take on another known generation is a different take still drawn; the
      // local capture on this seat (if any) releases on this frame, and the
      // matching record take is what the same frame clears.
      const openingHere = dictate.opening && localTakeSeat === key;
      const recordTake = recordSeat === key ? composer.take : null;
      const foreignRecord =
        recordTake !== null &&
        generation !== null &&
        recordTake.generation !== undefined &&
        recordTake.generation !== generation;
      if (held !== undefined && !openingHere && !foreignRecord) held.tookFrom = null;
      if (
        cancelledTake !== null &&
        cancelledTake.seat === key &&
        (generation === null ||
          cancelledTake.generation === null ||
          cancelledTake.generation === generation)
      ) {
        cancelledTake = null;
      }
    });
  });

  /**
   * The lists a draft is matched against, pulled when a list is opened rather
   * than on every frame.
   *
   * All five are built together on the pull, which is what keeps `held`'s
   * dependencies equal to the sources it reads. What the pull saves is the
   * record being replaced per frame, so a draft that opens nothing never
   * rebuilds a list it will not draw.
   */
  function sources(): Sources {
    return {
      forgeCommands: FORGE_COMMANDS,
      advertised: advisoriesFrom(record.slash_commands),
      files: filesFrom(record.file_index),
      agents: agentTypesFrom(record.subagents),
      sessions: resumeSessionsFrom(record.resume_sessions),
    };
  }
  const held = $derived(offer(box.draft, sources));
  const list = $derived(box.closed === box.draft ? null : held);

  // A new query is a new list, so a key starts at its first row again.
  $effect(() => {
    void box.draft;
    box.marked = 0;
  });

  // The reader's eye is in that slot: a prompt takes the box and the keyboard
  // with it, and the field takes it back when the box returns. **The browser
  // takeover owns the keyboard while it is up**: its hidden field is what
  // types into the page, and a box that took it back swallowed the phone's
  // typing into the chat behind the picture. **An open palette owns it too**:
  // the dialog's search box is where the reader is typing, so the field
  // behind the scrim must not pull the caret out from under the next key -
  // read untracked so closing the palette re-runs nothing here and leaves the
  // keyboard on the opener control Session's close restored.
  $effect(() => {
    if (ask !== null) return;
    if (surface.phase !== 'closed') return;
    if (untrack(() => paletteOpen)) return;
    if (field === null) return;
    refocusing = true;
    field.focus();
    refocusing = false;
  });

  // The dock's box belongs to the prompt, so what was written in it goes when
  // the prompt does - which is what the dock's own mount used to do for it.
  //
  // Keyed on the prompt's identity rather than on its absence: the next prompt
  // can arrive in the same frame as the last, and a release that only fires on
  // `ask === null` never sees that, so the words would come back in the box
  // that replaced them. **The key lives on the seat's own box**, so a visit to
  // another seat neither releases a parked hand-off's words nor forgets which
  // prompt they belong to.
  $effect(() => {
    // **A record that is not this seat's says nothing about this seat's
    // prompt**: between a seat switch and its own record the page still hands
    // over the seat being left's, and releasing on that would take a parked
    // hand-off's words with it.
    if (!owns) return;
    const key = ownKeyOf(ask);
    if (key === box.askKey) return;
    // **An answer this box gave carries its words out when its prompt leaves
    // the record** (row d182ae95). The core can resolve an answer whose words
    // are a longer landing's tail without spending that landing, so the
    // client's proof is what refuses the record's carried re-hand - but only
    // an answer that actually carried those words spends it: a refusal keeps
    // the prompt (and the words) standing, and a row answer carries none.
    //
    // **`answeredKey`, not just the take**: a batch's questions share one
    // tool id, and this effect runs before the one that clears the answer
    // mark, so the key is still the prompt that just left.
    const left = box.askKey;
    if (left !== null && box.answeredKey === left && box.answeredTake !== null) {
      box.landing.sent(boxKey(slot), box.answeredTake);
    }
    box.answeredTake = null;
    box.askKey = key;
    // **A new prompt must not bind a line an earlier crossing still owns**:
    // its words go to the draft now rather than under the new ask.
    if (key !== null && box.releaseOwed !== null) {
      carryBarWords();
      box.releaseOwed = null;
    }
    // **A line whose prompt is still crossing is the send's own** (row
    // d182ae95): the crossing clears it on success and carries it on failure,
    // so the ask's leave must not move words the prompt has already taken
    // into the chat's draft. The release is owed to the crossing's settle.
    if (box.barSending !== null) {
      box.releaseOwed = box.barSending;
      return;
    }
    // **Held words are not dropped with the ask that held them.** The record
    // can drop the ask before the listener that lowers the surface runs (an
    // answer from another view), and the line's words have to reach the
    // seat's draft before the line's own state is cleared - the person still
    // has to be able to read what they said. The carry moves the bar take's
    // mark itself, so it runs before the marks below are reset.
    carryBarWords();
    box.dockTaken = null;
    box.feedbackTaken = null;
    box.vaultTaken = null;
    box.dockDraft = '';
    box.dockLanded = null;
    box.barLanded = null;
    box.carried = null;
    // **The send-back box belongs to the prompt too.** Its open state and the
    // words written for the last held post do not come back in the box that
    // replaces it.
    box.feedbackOpen = false;
    box.feedbackDraft = '';
    box.feedbackLanded = null;
    box.vaultOpen = false;
    box.vaultDraft = '';
    box.vaultLanded = null;
    // **A vault-set take line belongs to the vault prompt too**, so it does
    // not stand over the next prompt's dock or the composer notice behind it.
    if (box.vaultLine) box.dictateLine = null;
    box.vaultLine = false;
    box.releaseOwed = null;
    barRefused = null;
    answeredFor = null;
  });

  /**
   * Whether the takeover's page is this seat's own.
   *
   * A surface outlives a seat switch - one page at a time, and its host keeps
   * running - so a page raised for another seat can be on screen while this
   * one has a hand-off parked. It is not this seat's page to answer from.
   */
  const surfaceIsMine = $derived(
    surface.phase !== 'closed' && surface.seat !== null && boxKey(surface.seat) === boxKey(slot),
  );

  /** Whether the takeover is up: its bar is on screen and this box is behind it. */
  const takeoverUp = $derived(surface.phase !== 'closed' && drawsSurface());

  /**
   * The hand-off this takeover stands in front of: this seat's parked ask.
   *
   * **The bar is where an ask under an open page can be seen at all** - the
   * card carrying its reason is drawn in the chat behind the takeover, so
   * with the page up the bar is the only place the ask can ride.
   */
  const takeoverAsk = $derived(
    surfaceIsMine && dockAsk?.kind === 'browser_hand_off' ? dockAsk : null,
  );

  /**
   * Whether the viewed page is a person window the ask's page opened, down an
   * `opener` chain: the surface follows a popup in and the ask stays parked on
   * the opener, so the page in front of the person is still the ask's.
   *
   * **Bounded**, so a list that names a cycle cannot turn the walk into a
   * loop. A page with no such chain to the ask's tab is not this ask's.
   */
  function followsFrom(tab: number): boolean {
    const viewed = surface.tab;
    const rows = surface.tabs?.rows ?? [];
    if (viewed === null) return false;
    const row = rows.find((one) => one.number === viewed);
    if (row === undefined || !row.person) return false;
    let opener: number | null = row.opener;
    for (let hops = 0; hops < 16; hops += 1) {
      if (opener === null) return false;
      if (opener === tab) return true;
      const parent = rows.find((one) => one.number === opener);
      opener = parent === undefined ? null : parent.opener;
    }
    return false;
  }

  /**
   * Whether the page is the one the ask asked for: up, on the tab the
   * hand-off named (or on any, when it named none), or on a person window
   * that page opened - the surface follows such a window in, and the person
   * must be able to finish from there rather than close it first. **Only then
   * are its answers offered**, by the bar or by a take's words - Done and Not
   * now are ways of answering THIS ask, and a page the session did not
   * prepare is not one. The dock's card asks the same question of its own
   * Open.
   *
   * **A failed page keeps them.** The person still has to be able to say the
   * host died rather than the page being wrong - that is what the feedback
   * line is for, and it is exactly what was done when the browser crashed
   * under a parked ask (live, 2026-10-28).
   */
  const answering = $derived(
    takeoverAsk !== null &&
      (surface.phase === 'live' || surface.phase === 'failed') &&
      (takeoverAsk.request.tab === null ||
        surface.tab === takeoverAsk.request.tab ||
        followsFrom(takeoverAsk.request.tab)),
  );

  /**
   * Whether the bar's line is where a take's words belong, and so whether the
   * bar draws it: **the takeover stands for this ask**, whatever phase it is
   * in. A page opening or failed, or one showing another tab, still has the
   * line as the only box the reader can see. Showing the words is not
   * answering - the doors and the send stay on `answering` - so a line that
   * cannot answer still carries what was spoken into it.
   */
  const barLineHolds = $derived(takeoverAsk !== null);

  /**
   * Whether the push-to-talk key belongs to the bar's line.
   *
   * **The ask is parked on the bar and the bar offers its own toggle**: a
   * press may open and focus the line only where the reader can also close
   * it. The page still opening, or showing a tab the hand-off did not name,
   * has no such control, so the key begins nothing there.
   */
  const barTakesKey = $derived(barLineHolds && answering);

  /**
   * Whether the dock is the box a landing belongs to.
   *
   * The prompt holding the slot is not enough on its own: the dock draws only
   * unblocked, and it only has a box to put words in where the kind offers one
   * - a question always draws its words row, a permission only when it offers
   * the notes option, and a held post never.
   */
  function toDock(): boolean {
    // **The takeover's note line is this dock's words box** while the
    // takeover stands for this seat's hand-off: the only text box on screen is
    // the bar's, so a take started at it belongs there - the same `notes` the
    // dock binds.
    if (barLineHolds) return true;
    // **The draft has the body**: a take begun in the field is the field's,
    // even with an ask parked behind it.
    if (box.draftOpen) return false;
    const asking = dockAsk;
    if (asking === null || blocker !== null) return false;
    if (asking.kind === 'question') return true;
    if (asking.kind === 'permission') {
      return asking.request.options.some((option) => option.kind === 'notes');
    }
    return false;
  }

  /**
   * A landed take puts its words where the reader was about to type, then the
   * box takes one green beat.
   *
   * Tracked on the notice alone: the draft is read through `untrack`, so what
   * this effect writes cannot re-run it. What the memory decides - whether
   * these words are this box's to place at all - is `landing.ts`'s; this is
   * only where the take began routing them.
   */
  $effect(() => {
    if (!owns) return;
    const held = composer.notice;
    const shown = boxKey(slot);
    // **A stale record generation is never adopted into a fresh arm.** While
    // a local open or capture is live on the shown seat the record may still
    // be drawing the take the reader abandoned; only a generation the start
    // frame named for that same take is passed, and the arm keeps the one
    // `onStarted` gave it otherwise. Without a local take the record's own
    // draw feeds the arm as before.
    const inFlight = untrack(() => {
      const generation = effectiveTake?.generation ?? null;
      const live =
        (dictate.opening && localTakeSeat === shown) ||
        (dictate.take !== null && boxKey(dictate.take.seat) === shown);
      if (!live) return generation;
      return startedTake !== null &&
        startedTake.seat === shown &&
        generation !== null &&
        startedTake.generation === generation
        ? generation
        : null;
    });
    if (held === null) {
      // **The take's number rides the empty notice too**: the arm keeps it
      // wherever the take is drawn, which is what proves a carried re-hand
      // this take's own (#3193 review).
      box.landing.place(shown, null, inFlight);
      // **A destination mark with no take behind it does not stand.** A socket
      // drop takes the arm with the capture, and once the record settles with
      // no take left, a mark a dropped take left behind would let another
      // caller's record take draw in the palette or send-back card. A
      // submitted take keeps its mark while its arm still stands: the words
      // are on their way to the box it names.
      if (
        untrack(
          () =>
            box.tookFrom !== null &&
            !box.landing.armed &&
            effectiveTake === null &&
            dictate.take === null &&
            !dictate.opening,
        )
      ) {
        box.tookFrom = null;
      }
      // The reactive half of the same memory: the row cannot read the
      // Landing's plain fields and re-render, and the notice's own row must
      // follow the words the moment they land here.
      box.landed = null;
      box.dismissed = null;
      return;
    }
    const words = box.landing.place(shown, held, inFlight);
    // Read untracked so the effect still runs on the notice alone.
    // **A box the answer took away is not a box to land in.** Answering a held
    // draft unmounts the dock before the core drops the ask, and the words
    // belong in the composer then - the send-back field's state is about to be
    // cleared with the prompt.
    const feedbackHolds = untrack(
      () => box.tookFrom === 'feedback' && box.feedbackOpen && dockAsk !== null,
    );
    const vaultHolds = untrack(() => box.tookFrom === 'vault' && box.vaultOpen && dockAsk !== null);
    const paletteAt = untrack(() =>
      box.tookFrom === 'palette' && paletteOpen ? paletteBox : null,
    );
    // **A landing the memory already placed is not a second one.** The record
    // hands the same notice over on every write, so the memory - not a re-read
    // of the text - is what keeps the send-back box from taking the words
    // twice and the clipboard from being written twice.
    if (words === null) {
      // **A take's failure line belongs where it was pressed**, like its
      // words: the palette draws it under its pin, and the vault note's dock
      // draws it as the take line rather than the composer's own notice
      // behind the dialog or card.
      //
      // **Not the notice the arm was set under**: a record write during the
      // open re-hands the previous take's line, and routing that stale line
      // here would redraw it and clear the mark the new take still needs.
      if (held.kind === 'line' && !box.landing.under(held)) {
        const written = { tone: held.tone, text: held.text };
        if (paletteAt !== null) {
          paletteLine = written;
          paletteNotice = noticeIdentity(held);
        } else if (vaultHolds) {
          box.dictateLine = written;
          box.vaultLine = true;
        }
        // **The take ended on its line**, so the destination mark goes with
        // it: a stale mark would let another caller's take draw here.
        box.tookFrom = null;
      }
      return;
    }
    // **Where the words go is where the take began, checked against what is
    // still on screen.** A take the dock's own row never touched still belongs
    // to the dock when the dock was the box it started under - routing it by
    // the reader's last touch wrote it into a draft nobody could see - and a
    // take begun in the composer keeps its words even when a prompt arrived
    // mid-flight.
    const barHolds = untrack(() => box.tookFrom === 'dock' && toDock());
    const onBar = untrack(() => barLineHolds);
    if (feedbackHolds) {
      box.feedbackDraft = joined(
        untrack(() => box.feedbackDraft),
        words,
      );
      box.feedbackLanded = words;
      box.feedbackTaken = noticeIdentity(held);
      box.landing.placed(held);
    } else if (vaultHolds) {
      box.vaultDraft = joined(
        untrack(() => box.vaultDraft),
        words,
      );
      box.vaultLanded = words;
      box.vaultTaken = noticeIdentity(held);
      box.landing.placed(held);
      // A truncated take says so on the row the words landed in: the dock's
      // take line, since the composer's notice is not on screen behind it.
      const truncated = noticeLine(held, true);
      if (truncated !== null) {
        box.dictateLine = truncated;
        box.vaultLine = true;
      }
    } else if (paletteAt !== null) {
      paletteAt.set(words);
      box.landing.placed(held);
      const truncated = noticeLine(held, true);
      if (truncated !== null) paletteLine = truncated;
    } else if (barHolds) {
      box.dockDraft = joined(
        untrack(() => box.dockDraft),
        words,
      );
      box.dockLanded = words;
      box.dockTaken = noticeIdentity(held);
      box.barLanded = onBar ? words : null;
      // **The memory is marked where the words went** (#1360): the dock's
      // row holds them now, so a carried re-hand on a later read must not
      // append them a second time.
      box.landing.placed(held);
    } else {
      // The words THIS DRAFT took, which is what its cut row reads: the dock's
      // take left them in the dock, and a memory set for it here would put a
      // note about words that never arrived in this draft.
      box.landing.placed(held);
      box.landed = noticeIdentity(held);
      box.draft = joined(
        untrack(() => box.draft),
        words,
      );
      box.barLanded = null;
    }
    // **The take has landed, so its destination mark goes with it**, whether
    // it went to a send-back box, the dock, the palette, or this draft when
    // the palette closed under it: a mark left standing would let another
    // caller's record take draw here as this box's own.
    box.tookFrom = null;
    box.beatAt = Date.now();
    // **Every landing copies its words.** One write per landing, overwriting
    // what the clipboard held; a page with no clipboard or a refused write
    // costs the reader nothing that just landed. The helper picks the path
    // the client runs on - the shell's plugin, the browser's clipboard, or a
    // copied selection - and draws nothing whichever it takes.
    void copyToClipboard(words);
    // The words come with the keyboard, so an immediate Enter sends what just
    // landed. The guards above already make this the landing rather than every
    // frame. When the words went to the dock this handle still holds the element
    // the prompt replaced - destroyed with the box, so detached, and taking no
    // focus - and the dock brings its own box back from its `land`. The
    // send-back box brings its own back from its `feedbackLand`, the vault note
    // brings its own back from its `vaultLand`, and the palette puts the caret
    // back in its own search box. **An open palette keeps the keyboard**, so a
    // landing behind the dialog leaves the caret in its search box.
    if (!feedbackHolds && !vaultHolds && paletteAt === null && !untrack(() => paletteOpen)) {
      field?.focus();
    }
  });

  /**
   * **Words held for the bar are never dropped under it.** Lowering the
   * takeover takes the line away while the ask is still parked - so what the
   * line holds goes into the chat's draft (joining whatever was there) and
   * the hand-off's card says where they went, since the composer is behind
   * the card until the ask is answered.
   */
  function carryBarWords(target = box): void {
    if (target.barLanded === null) return;
    const held = untrack(() => target.dockDraft);
    // **A line the reader emptied has nothing to hand over**: carrying an
    // empty string would leave the card claiming words that are not there.
    const speaks = held.trim() !== '';
    if (speaks) {
      target.draft = joined(
        untrack(() => target.draft),
        held,
      );
    }
    // **The take moves with its words** (row d182ae95): the draft is the box
    // holding them now, so its send is what spends the proof. Left on the
    // dock, a reopened hand-off would answer with the reader's own words and
    // spend a take that never left the draft. A line the reader emptied
    // carries no words, so it moves no mark.
    if (speaks && target.dockTaken !== null) target.landed = target.dockTaken;
    target.dockTaken = null;
    target.carried = speaks ? held : null;
    target.dockDraft = '';
    target.dockLanded = null;
    target.barLanded = null;
  }

  $effect(() => {
    // **Only while the ask is still parked.** When the ask itself resolves -
    // or the reader answers it, which stands `dockAsk` down - the line's words
    // go with the prompt that owned them, as any draft does; it is the line
    // being taken away UNDER the ask (the takeover lowered) that must not
    // lose them.
    if (box.barLanded === null || dockAsk === null) return;
    if (barLineHolds) return;
    // **A line whose prompt is still crossing is the send's own** (row
    // d182ae95): lowering the bar must not carry words the prompt took; the
    // crossing's settle runs the release.
    if (box.barSending !== null) {
      box.releaseOwed = box.barSending;
      return;
    }
    carryBarWords();
  });

  /**
   * Close the beat's window, which is the one repaint it owes.
   *
   * The window is a comparison and this only its schedule: every run arms from
   * the landing's own instant, and the write is the deadline itself, so an
   * early fire still closes the window.
   */
  $effect(() => {
    const at = box.beatAt;
    if (at === null) return;
    const left = at + BEAT_MS - Date.now();
    const timer = setTimeout(() => {
      clock = at + BEAT_MS;
    }, left);
    return () => clearTimeout(timer);
  });

  // A turn that has settled is no longer working on anything, so the line that
  // names what the reader sent goes with it.
  $effect(() => {
    if (!record.header.turn_in_flight) box.sent = null;
  });

  // A turn going in flight is the core taking the send: the mark that says it
  // has not come off, and the words stay on screen until the conversation
  // carries its own copy of them (the column clears the echo on those).
  //
  // Gated on `owns`, like the landing above it: between a switch and the new
  // seat's first record the record in hand is the seat being left's, and its
  // turn says nothing about a send on the seat being shown. `take` itself
  // refuses a send posted into a turn already running, so this fires only for
  // a send the turn it names actually started.
  $effect(() => {
    if (!owns) return;
    if (record.header.turn_in_flight) echoes.takeAll(boxKey(slot));
  });

  /**
   * The prompt changing is the answer landing.
   *
   * A refusal arrives while the prompt still waits, so a read that names a
   * different prompt - or none - is the news that the answer this composer sent
   * is not outstanding any more, and the line about it goes with the prompt.
   */
  $effect(() => {
    const current = ask;
    if (box.answered === null) return;
    if (current !== null && askToolId(current) === box.answered) return;
    box.answered = null;
    box.answeredKey = null;
    box.answeredTake = null;
    box.refusal = null;
  });

  /**
   * A command the socket refused, which is a refusal about something this
   * composer sent and is still waiting on.
   *
   * An answer counts while its prompt is still the core's, and a send counts
   * until the turn it started is in flight - so a refusal that arrives while
   * neither is outstanding belongs to another page, and drawing it here would
   * put a stranger's failure in the reader's box.
   */
  $effect(() => {
    return connection.onMessage((message) => {
      if (message.kind !== 'error') return;
      // An answer the core refused but did NOT resolve: the draft is still
      // waiting, so the card comes back with the reason rather than standing
      // down for good.
      if (message.what === 'empty_slack_feedback') {
        box.answered = null;
        box.answeredKey = null;
        box.ended = null;
        box.refusal = message.why;
        return;
      }
      // The answer to a draft the core no longer holds, refused by its own
      // operation's name: the dock is gone by then, so the reason is drawn
      // where it stood. A generic `dispatch` refusal cannot say which command
      // it was about, and would be read as the dock's own.
      if (message.what === 'respond_slack_post') {
        // The answer was not taken, so nothing it carried left: a prompt that
        // leaves later is not this answer's send.
        box.answeredTake = null;
        box.ended = { tone: 'warn', text: message.why };
        return;
      }
      // The hand-off's own answer, refused by its own operation's name on the
      // same terms: the dock is gone by then, and the reason belongs where it
      // stood.
      if (message.what === 'respond_browser_hand_off') {
        // The answer was not taken, so nothing it carried left: a prompt that
        // leaves later is not this answer's send.
        box.answeredTake = null;
        box.ended = { tone: 'warn', text: message.why };
        return;
      }
      if (message.what === 'respond_terminal_hand_off') {
        // The answer was not taken, so nothing it carried left: a prompt that
        // leaves later is not this answer's send.
        box.answeredTake = null;
        box.ended = { tone: 'warn', text: message.why };
        return;
      }
      if (message.what === 'respond_document_hand_off') {
        // **The card is still standing**, so the reason lands on it: a refused
        // answer brings the card back live with the sentence, and the shown
        // ask's mark comes off with it. With the ask gone there is no card to
        // raise, and the reason is drawn where it stood.
        if (box.answered !== null) {
          box.answeredTake = null;
          box.refusal = message.why;
          return;
        }
        box.answeredTake = null;
        box.ended = { tone: 'warn', text: message.why };
        return;
      }
      if (message.what === 'respond_settings_write') {
        // The answer was not taken, so nothing it carried left: a prompt that
        // leaves later is not this answer's send.
        box.answeredTake = null;
        box.ended = { tone: 'warn', text: message.why };
        return;
      }
      if (message.what === 'respond_vault_ask') {
        // **The card is still standing, so the reason lands on it.** A vault
        // card no longer stands down on the click: it waits for the seat's
        // pending read to drop the ask. A refusal means that answer was not
        // taken, so the card comes back live with the sentence and can be
        // answered again. With the ask already gone there is no card to
        // raise, and the reason is drawn where it stood.
        //
        // **The tag names the operation, not the ask, and today that is
        // enough.** The only refusal the core sends under this name is
        // `NoVaultAskWaiting` - an answer for a call this seat no longer
        // holds - and a composer sends at most one vault answer for the
        // card it draws, so the sentence necessarily belongs to that card.
        // The pre-dispatch guard's refusal is a generic `dispatch` and lands
        // on the box that sent it. A second reason tagged here would need
        // the frame to carry an id before this arm could tell two cards
        // apart.
        if (box.answered !== null) {
          box.refusal = message.why;
          return;
        }
        // The answer was not taken, so nothing it carried left: a prompt that
        // leaves later is not this answer's send.
        box.answeredTake = null;
        box.ended = { tone: 'warn', text: message.why };
        return;
      }
      if (message.what !== 'dispatch') return;
      // **A numbered refusal belongs to the press it names, matched or not.**
      // The send minted a dispatch id and the core echoes it, so two seats
      // waiting on a send are not both marked, and a refusal that lands after
      // the reader moved still reaches its own send (#1583). **A press with no
      // echo left is not another send's**: a second quick send takes the
      // seat's one echo, and marking what is outstanding with the older
      // press's reason would be a stranger's failure (#1583). Only a server
      // that predates the field names none, and that is the fallback below.
      if (typeof message.dispatch_id === 'number') {
        // **A press with no echo is the seat's core-answered press, not any
        // seat's.** A command the core answers itself posts no echo because no
        // turn will carry its words, so the refusal is drawn on the box that
        // minted the id - never on whatever seat the reader is showing now.
        if (!echoes.refuseDispatch(message.dispatch_id, message.why)) {
          const refused = boxes.answered(message.dispatch_id);
          if (refused !== undefined) {
            refused.answeredDispatch = null;
            refused.sent = null;
            refused.ended = { tone: 'warn', text: message.why };
          }
        } else {
          // **A crossed prompt refused later takes its images with it.** The
          // pile's retry is words-only, so the box that sent them says so
          // rather than letting the reader believe they went.
          const sent = boxes.carriedBy(message.dispatch_id);
          if (sent !== undefined) {
            sent.pasteLine = {
              tone: 'bad',
              text: 'The images did not go with the refused prompt.',
            };
          }
        }
        return;
      }
      // **A take's own refusal is not an answer's.** This composer knows it
      // dispatched one, and the wire's `what` cannot say which command a
      // `dispatch` refusal was about - so an outstanding answer would take a
      // refused take as its own reason and clear the stand-down that stops it
      // being sent twice.
      if (dictate.opening || untrack(() => dictate.take) !== null) {
        box.dictateLine = { tone: 'bad', text: message.why };
        return;
      }
      if (box.answered !== null) {
        // **A refused answer sent nothing** (row d182ae95): the prompt stays
        // parked and the words stay in the box, so a later leave of the
        // prompt must not spend the take it was carrying.
        box.answeredTake = null;
        box.refusal = message.why;
        return;
      }
      // The words stay where they are and the reason is named beside them: a
      // refusal that put the text back in the box landed it over whatever the
      // reader had typed since. The seat to name is the one waiting, which is
      // the only thing the error's own shape can be read against.
      for (const key of echoes.outstanding()) echoes.refuseAll(key, message.why);
    });
  });

  /**
   * Stop the turn this seat is running, which the view this client replaced
   * bound to Escape.
   *
   * Fire-and-forget like a send: the turn ending is what says the stop landed,
   * and it arrives as the header's own state going quiet rather than as a
   * reply. The draft is left alone, since the reader may be steering with it.
   */
  function stop(): void {
    try {
      void connection.dispatch({ cancel: { key: slot } }, slot);
    } catch (error) {
      // A closed socket has nothing to stop, and the control goes with the
      // turn that would have drawn it - but the click did nothing and that is
      // reported rather than swallowed.
      report('the stop was not sent', error);
    }
  }

  /** Send the draft, and remember the command when the draft was one. */
  function send(): void {
    // **The press's own seat is read here, once.** The composer stays mounted
    // across a seat switch and `box` is swapped under it, so the arms below -
    // which run when the transport answers, an IPC round trip away on the
    // desktop and Android shells - would otherwise land on whichever seat the
    // reader moved to.
    const at = box;
    // Trimmed at the ends as the view this client replaced trimmed its own
    // submit: picking a row off the list leaves a trailing space for the next
    // word, and an answer that goes out as `/compact ` is one nothing asked
    // for.
    const text = at.draft.trim();
    // **An image alone is a prompt**, the way an image-only queued prompt
    // already is on the wire: a screenshot with no words still sends.
    const riding = at.ridingAttachments();
    if (text === '' && riding.length === 0) return;
    // **A read still coming is not dropped.** The prompt would leave without
    // the image the reader just pasted, so the press waits for the bytes.
    if (at.attachments.some((image) => image.state === 'reading')) return;
    // The chips this press is taking, so the crossing can clear exactly these
    // and leave a chip pasted while it was in flight for the next prompt.
    const carried = at.attachments.map((image) => image.id);
    const atSlot = slot;
    const atKey = boxKey(atSlot);
    const wasRunning = running;
    // **A crossing press is the same send asked twice.** The words stay in the
    // box until the answer, so Enter and the send button are still offered
    // over them; a second press would dispatch the same words under a second
    // uuid. The takeover path guards its own send the same way.
    if (at.crossing !== null) return;
    const [first = ''] = text.split(/\s+/);
    // **A prompt the core answers itself draws no row** (#2816): a forge
    // command, a misuse or a slash name this session cannot run never reaches
    // a model, so no turn carries its words and the echo would stand as a row
    // nothing clears. The core's answer is the feedback. Read at the press,
    // like everything else here.
    const advertised = advisoriesFrom(record.slash_commands).map((row) => row.name);
    const answered = coreAnswers(first, advertised);
    // **A core-answered command takes no prompt and no image.** The command
    // runs and the prompt never reaches a model, so an image-bearing press
    // would discard its chips with no word; the draft keeps them and says
    // which command cannot take them.
    if (answered && riding.length > 0) {
      at.pasteLine = {
        tone: 'bad',
        text: 'That command takes no image; remove it to run the command.',
      };
      return;
    }
    // The prompt's own id is minted here and rides the frame: the CLI emits
    // that prompt's lifecycle frames only under a client-supplied uuid, and
    // the queued row the core echoes back carries the same id - so this send,
    // its row and its frames are one thing by id, never by order or text.
    const uuid = mintPromptId();
    // **Every surface that sends is this client's hand.** The id is remembered
    // beside the pending row: a parked reader's own send carries the column to
    // the foot, and a send from the phone must only count in the badge.
    echoes.remember(atKey, uuid);
    // **The press's own number, which a refusal echoes back** (#1583): it is
    // what tells this send from another seat's when the reason arrives.
    const dispatch = echoes.mint();
    at.crossing = dispatch;
    // A new press retires the lines the last one left. **At the press, not at
    // the answer**: a refusal written while the frame is crossing (a paste
    // this send never carried) describes the draft as it is now, and an
    // answer arriving later must not erase it.
    at.sendLine = null;
    at.pasteLine = null;
    // **The message lives in the queue from the press.** Its one home until
    // the core answers is the pile's card, drawn as `sending`; a refusal keeps
    // it there with the reason and a retry. The chat draws it only when the
    // core's own start row arrives.
    //
    // **A core-answered command draws no row** (#2816): a forge command or a
    // slash name this seat cannot run never reaches a model, so nothing would
    // settle a card for it. The core's own answer is the feedback.
    // The take whose words the press emptied into a PROMPT, by identity:
    // those words are the queue's from here, and the proof that a later page
    // could take them back is spent once the frame crosses (row d182ae95). A
    // core-answered command sends nothing to a model, so the take stands.
    const tookLanding = !answered ? at.landed : null;
    if (!answered) {
      echoes.post(atKey, uuid, text, runningAt(connection, atSlot, wasRunning), dispatch);
      // The box empties on the press: the words are the queue's now, so a send
      // that fails is still there to retry rather than lost with the box.
      if (at.draft.trim() === text) {
        at.draft = '';
        if (tookLanding !== null) at.landed = null;
      }
    }
    let crossing: Promise<unknown>;
    try {
      // A prompt is fire-and-forget: its outcome rides the subscription rather
      // than a reply.
      crossing = connection.dispatch(
        {
          prompt_under: {
            key: atSlot,
            text,
            // The images the draft carries ride the prompt they were pasted
            // for, in the wire's own shape (`ImageAttachment`).
            attachments: riding,
            uuid,
            source: 'you',
            dispatch_id: dispatch,
          },
        },
        atSlot,
      );
    } catch {
      // A closed socket throws rather than answering: the pending row says so,
      // with the retry the reader came back for.
      at.crossing = null;
      echoes.refuse(atKey, uuid, CONNECTION_DOWN);
      if (carried.length > 0) at.pasteLine = imagesStay(text);
      return;
    }
    void crossing.then(
      () => {
        // **The take's words crossed with the prompt** (row d182ae95). The
        // stored proof is for words a page lost while they were unsent, and a
        // send ends that: a page that comes later must not take the record's
        // carried re-hand of them back into its box. Spent before the newest
        // press's guard below: an older crossing whose frame left sent its
        // words whatever the box holds now.
        if (tookLanding !== null) at.landing.sent(atKey, tookLanding);
        // The newest press owns the box: a crossing an older one still held
        // would be a send the reader has already asked again.
        if (at.crossing !== dispatch) return;
        at.crossing = null;
        // The images were the prompt's: they leave with it, and a send that
        // never crossed keeps them in the box for the next press. The line a
        // failed send left was already retired at the press, so nothing a
        // refusal wrote during the crossing is erased here.
        at.clearAttachments(carried);
        // What a refusal arriving after this crossing needs to disclose: the
        // press it names, and whether IMAGES actually rode it - a refused
        // chip that never reached `prompt_under.attachments` lost nothing.
        at.lastCarried = { dispatch, images: riding.length > 0 };
        // The transport took the frame; the core's word is what the row waits
        // for next, and the 30 s bound is measured from here.
        echoes.accept(atKey, uuid, Date.now());
        // **And it never starts a turn either**, so the blocked "Running
        // <command>" line has nothing to wait for: no record update follows to
        // clear it, and the field would stay away with it. The id is kept so a
        // refusal of this press lands on this seat's box and no other.
        at.answeredDispatch = answered ? dispatch : null;
        if (first.startsWith('/') && !answered) at.sent = first;
        // What the reader typed while the frame crossed is not this send's to
        // take: the box empties only while it still holds exactly the words
        // that left it. A core-answered command keeps them until here, because
        // it draws no card to carry them.
        if (answered && at.draft.trim() === text) at.draft = '';
      },
      (why: unknown) => {
        // A failure that is not the newest press has nothing left to say.
        if (at.crossing !== dispatch) return;
        // The frame did not cross, so this send did not happen: its row says
        // so, with the words kept where the retry can find them. **The
        // transport's own words are the reason** - a write that failed on an
        // open socket is not the closed connection the page's copy names,
        // and the row should say which one it was.
        at.crossing = null;
        echoes.refuse(atKey, uuid, why instanceof Error ? why.message : String(why));
        if (carried.length > 0) at.pasteLine = imagesStay(text);
      },
    );
  }

  /**
   * The keys the field answers to, which are two surfaces in one slot: while a
   * list is open its keys win, and otherwise Enter sends.
   */
  function onkey(event: KeyboardEvent): void {
    if (list !== null && list.rows.length > 0) {
      if (event.key === 'ArrowDown') {
        event.preventDefault();
        box.marked = (box.marked + 1) % list.rows.length;
        return;
      }
      if (event.key === 'ArrowUp') {
        event.preventDefault();
        box.marked = (box.marked - 1 + list.rows.length) % list.rows.length;
        return;
      }
      if (event.key === 'Escape') {
        event.preventDefault();
        box.closed = box.draft;
        return;
      }
      if (event.key === 'Enter') {
        event.preventDefault();
        pick(box.marked);
        return;
      }
    }
    if (event.key === 'ArrowUp' && box.draft === '') {
      // An empty box hands up to the queue's pile stop or, when no pile stop
      // is drawn, to the refused conversation's Retry chip; the pile's own
      // down/Escape and the chip's down/Escape return to the box. Only when
      // the box is empty - a draft uses up and down for its own lines.
      const page = field?.closest('.session-page');
      const target =
        page?.querySelector<HTMLElement>('.pile [role="listbox"], .pile .qends') ??
        page?.querySelector<HTMLElement>('.conv .hold button.chip:not([disabled])');
      if (target !== null && target !== undefined) {
        event.preventDefault();
        target.focus();
        return;
      }
    }
    if (event.key !== 'Enter' || event.shiftKey) return;
    event.preventDefault();
    send();
  }

  /** Write the marked row into the draft, replacing the token it opened on. */
  function pick(at: number): void {
    const row = list?.rows[at];
    if (list === null || row === undefined) return;
    box.draft = `${box.draft.slice(0, list.from)}${row.insert} `;
    box.closed = null;
    // The click landed on the row, so the field takes the keyboard back with
    // the words - the reader is typing again rather than having chosen a button.
    field?.focus();
  }

  /** The reader's own typing is what dismisses a notice row. */
  function oninput(): void {
    // **A failed send's line goes with the words it was about.** The reader
    // types over the words that never left, so the line would otherwise stand
    // over a draft it no longer describes - and a later failure with the same
    // words must be free to draw again.
    box.sendLine = null;
    // A refused paste's line goes the same way; the chip refusals stay on
    // their chips, where the image they name is drawn.
    box.pasteLine = null;
    box.dismissed = notice?.text ?? null;
  }

  /**
   * Take the images a paste carries, leaving every other paste to the field.
   *
   * **An image-only paste does not also type its name into the draft** - the
   * chip is where the image draws - so that event is taken. A paste carrying
   * no image (the reader's own text) is the field's and is left alone, and a
   * paste carrying words BESIDE an image is left to insert its words while
   * the image becomes a chip. The box reads and bounds each image and draws
   * its chip at once, so the reader can keep typing while the bytes come.
   */
  function onpaste(event: ClipboardEvent): void {
    const items = event.clipboardData?.items;
    if (items === undefined || items === null) return;
    const files: File[] = [];
    let words = false;
    for (let held = 0; held < items.length; held += 1) {
      const item = items[held];
      if (item?.kind === 'string' && item.type === 'text/plain') words = true;
      if (item?.kind !== 'file' || !item.type.startsWith('image/')) continue;
      const file = item.getAsFile();
      if (file !== null) files.push(file);
    }
    if (files.length === 0) return;
    // **A paste that carries words as well as an image keeps both.** The
    // field's own default insert is what types the words, so the event is
    // taken only for an image-only paste, whose default insert is nothing the
    // draft should hold; taking a mixed one dropped the words for good.
    if (!words) event.preventDefault();
    // **The paste's own seat**, read before anything is read off the
    // clipboard: the chips belong to the draft they were pasted into. A new
    // paste also retires the line the last refusal left, and the dismissal
    // that would hide a repeat of the same words.
    const at = box;
    at.pasteLine = null;
    box.dismissed = null;
    for (const file of files) void at.attach(file);
  }

  /**
   * The push-to-talk key, shared with every other surface that takes typing:
   * the same binding, the same press-and-release rule, and the same gate on
   * the install offering dictation at all.
   *
   * The one thing that is this box's own is where a begin puts the keyboard:
   * **it comes to the box before the take starts**, because the shortcut is
   * how a reader begins without the mouse and the transcript lands where
   * their keys already are. The guard is insurance rather than a live
   * condition: while a prompt has the slot the composer's field is morphed
   * away, so there is no element to focus and no observable difference to
   * pin. It becomes load-bearing the day a morph keeps the field mounted
   * under the dock.
   *
   * **Under a takeover the bar's line is that box.** It is the only text box
   * above the page, so a begin opens it if it was shut and puts the keyboard
   * in its field; the page under the bar keeps every press that is not a
   * take's own.
   */
  bindPushToTalk({
    dictate: () => dictate,
    offered: () => dictation,
    bind: () => composer.bind,
    mode: () => composer.mode,
    // The read wait begins nothing: its hold draws no field, and a take
    // started there would carry words into a draft the reader cannot see.
    // The other holds still allow a take (a Failed seat relies on it), so
    // this keys on the read hold rather than on `reading`.
    machine: () => machineInForce(composer) !== null || blocker?.status === true,
    // **Only where the bar's own toggle is offered**, so a press can never
    // open a line the reader has no control to close (the page still opening,
    // or on a tab the hand-off did not name).
    barLine: () => barTakesKey,
    onBegin: () => {
      // **A key press is the composer's own**, so a destination a refused
      // press left behind is not this take's to inherit.
      pressedFrom = null;
      // **The palette's dialog owns the keyboard while it is open**: a key press
      // there belongs to its box, and pulling focus into the composer behind the
      // scrim would take the reader's next keys with it.
      if (paletteOpen) return;
      if (barTakesKey) {
        // The line is always drawn, so the field takes the keyboard once the
        // render lands.
        void tick().then(() => barField?.focus({ preventScroll: true }));
        return;
      }
      // Never scrolls: the box is already on screen, and a key press that
      // scrolled the page would move the chat under the reader.
      if (focusOf(where) === 'composer') field?.focus({ preventScroll: true });
    },
  });

  /**
   * The Escape a live take consumes and the panel's own: registered on the
   * window rather than on the field, so it arrives wherever the focus is -
   * the same rule the view this client replaced applied. It stays here rather
   * than moving into the shared mic, because this page draws its dock in the
   * control's place while a prompt holds the slot and the key must keep
   * working then. **The running turn's rung is the second listener below**:
   * a bubble-phase one, so every other door on the page is asked first.
   */
  $effect(() => {
    if (!dictation && !running) return;
    const onDown = (event: KeyboardEvent): void => {
      if (event.key !== 'Escape') return;
      // **An open modal owns Escape**: the dialog closes and a live take or
      // panel behind it stays, the rule the takeover bar already keeps.
      if (modalOpen()) return;
      // A live take consumes Esc: the surfaces under it never see the key, so
      // one press is one command and the list a field would close stays where
      // it is. A take still OPENING counts, for the same reason a reader
      // cannot tell the two apart - and so does this page's own capture
      // before the record has drawn it, which a send-back row already shows.
      if (liveTake) {
        event.preventDefault();
        event.stopPropagation();
        dropTake();
      } else if (takeIsCancelled) {
        // **A cancelled take the record still shows owns the key until that
        // record clears it**: the card is gone and no take is live, so without
        // this the same Escape would fall through to the turn stop or a
        // prompt's reject behind a take nobody sees any more.
        event.preventDefault();
        event.stopPropagation();
      } else if (dictate.panel) {
        // The next Escape belongs to the panel, which is the surface that is
        // open rather than a take that is not.
        event.preventDefault();
        event.stopPropagation();
        dictate.panel = false;
        field?.focus();
      }
    };
    /**
     * **The last rung is the turn's** (the maintainer, 2026-10-15): the view this client
     * replaced bound Escape to the stop, and the button carries that same
     * dispatch - so a key every other surface declined stops the running
     * turn, and with nothing to stop it is left to the OS, which is where
     * leaving fullscreen lives.
     *
     * **It is a bubble-phase listener, and it stays one.** The take and the
     * panel above claim the key at capture and silence everything under them;
     * the turn is a stop the reader could also click, so it waits - every
     * door on the page (the rail, the list, the queue, the segments) marks
     * its claim with `preventDefault`, and this asks after all of them. It
     * also declines where the answer is not the reader's to give: a parked
     * ask holds the turn open, and interrupting it would kill the prompt and
     * the words the reader typed into it.
     */
    const onTurn = (event: KeyboardEvent): void => {
      if (event.defaultPrevented || event.repeat || event.isComposing) return;
      if (event.key !== 'Escape') return;
      // **An open modal owns Escape**: the running turn is not stopped behind a
      // dialog that is taking the key.
      if (modalOpen()) return;
      if (liveTake || takeIsCancelled || dictate.panel) {
        return;
      }
      if (ask !== null || list !== null) return;
      if (!running) return;
      event.preventDefault();
      stop();
    };
    window.addEventListener('keydown', onDown, true);
    window.addEventListener('keydown', onTurn);
    return () => {
      window.removeEventListener('keydown', onDown, true);
      window.removeEventListener('keydown', onTurn);
    };
  });

  /**
   * **The box is the keyboard's** (the maintainer, 2026-10-15).
   *
   * A printable key with the window focused lands in the composer, Tab keeps
   * the keyboard in the box - cycling its own controls, never walking the
   * pane - and Enter sends, which the field's own handler already does.
   * Everything else is the pointer's: a reader typing into the app should
   * never watch the focus wander. A key pressed while another field has the
   * keyboard is that field's (the palette's, the dock's), and a composer that
   * is not drawing a field at all (a take, a blocked state) leaves the key
   * alone rather than swallowing it.
   */
  $effect(() => {
    const rootOf = (): HTMLElement | null =>
      field === null ? document.querySelector('.comp') : field.closest('.comp');
    const tabbables = (): HTMLElement[] => {
      const at = rootOf();
      if (at === null) return [];
      // **Only genuinely focusable controls**: an `[href]` selector also
      // matches the SVG `<use href>` icons inside buttons, and focusing one
      // is a no-op that stalls the Tab cycle.
      const all = [
        ...at.querySelectorAll<HTMLElement>('a[href], button, input, textarea, select, [tabindex]'),
      ].filter(
        (el) =>
          el instanceof HTMLElement &&
          el.tabIndex >= 0 &&
          !el.hasAttribute('disabled') &&
          el.offsetParent !== null,
      );
      // **The field leads whatever else the box holds.** The live row's chips
      // sit above it in the DOM, and a Tab from the page must still come to
      // the box's own keyboard rather than to a strip button.
      return field !== null && all.includes(field)
        ? [field, ...all.filter((el) => el !== field)]
        : all;
    };
    const onKey = (event: KeyboardEvent): void => {
      if (event.defaultPrevented) return;
      // An open modal owns the keyboard: the palette's dialog cycles its own Tab
      // and takes its printable keys; the composer behind it keeps none.
      if (paletteOpen) return;
      // **A live takeover owns the keyboard**: its keys belong to the page
      // under the bar, not to a composer drawn behind it.
      if (surface.phase !== 'closed') return;
      if (event.metaKey || event.ctrlKey || event.altKey) return;
      const active = document.activeElement;
      const typing =
        active instanceof HTMLTextAreaElement ||
        active instanceof HTMLInputElement ||
        (active instanceof HTMLElement && active.isContentEditable);
      const at = rootOf();
      if (event.key === 'Tab') {
        // A field outside this box keeps its own Tab; inside it - and from
        // anywhere else on the page - the keyboard cycles the box. The pile's
        // ending stop and the hold box's Retry chip keep their own Tab so the
        // ending retry controls are reachable.
        if (typing && (at === null || !at.contains(active))) return;
        if (
          active instanceof Element &&
          (active.closest('.pile') !== null || active.closest('.conv .hold') !== null)
        )
          return;
        const list = tabbables();
        if (list.length === 0) return;
        event.preventDefault();
        const from = list.indexOf(active as HTMLElement);
        const step = event.shiftKey ? -1 : 1;
        const next = from === -1 ? 0 : (from + step + list.length) % list.length;
        list[next]?.focus({ preventScroll: true });
        return;
      }
      // **The refused conversation's Retry chip hands the keyboard back to the
      // box** on Escape or ArrowDown, mirroring the pile's ending stop and
      // keeping Escape from falling through to the running-turn stop.
      if (
        active instanceof Element &&
        active.closest('.conv .hold button.chip') !== null &&
        (event.key === 'Escape' || event.key === 'ArrowDown')
      ) {
        event.preventDefault();
        field?.focus({ preventScroll: true });
        return;
      }
      // **A keyboard-reached retry control keeps its own Space.** Space
      // activates a focused button natively, so the printable-key landing
      // leaves that one key to the pile's ending stop and the refused
      // conversation's Retry chip; every other printable key still lands in
      // the box.
      if (
        active instanceof HTMLButtonElement &&
        active.closest('.pile, .conv .hold') !== null &&
        event.key === ' '
      )
        return;
      if (typing || event.key.length !== 1) return;
      const element = field;
      if (element === null) return;
      const area = element as HTMLTextAreaElement;
      event.preventDefault();
      area.focus({ preventScroll: true });
      const end = area.value.length;
      area.setSelectionRange(end, end);
      area.setRangeText(event.key, end, end, 'end');
      area.dispatchEvent(new Event('input', { bubbles: true }));
    };
    window.addEventListener('keydown', onKey, true);
    return () => window.removeEventListener('keydown', onKey, true);
  });

  /**
   * **A started take keeps the caret on the mic** (the maintainer, 2026-10-09).
   *
   * The row gate moves the mic from the field's line down to the bottom row the
   * moment a take exists, which destroys and rebuilds the button - so a reader
   * who pressed it from the keyboard loses the caret to the body, and the
   * phone's press-again to finish lands a row below where the finger left it.
   * If the mic is what they were on, it stays what they are on.
   */
  $effect(() => {
    if (effectiveTake === null) return;
    if (!untrack(() => fromMic)) return;
    fromMic = false;
    // **An open palette keeps the keyboard**: its search box is where the
    // reader is typing, so a take started behind the scrim must not pull the
    // caret onto the mic. Read untracked so closing the palette does not
    // re-run this effect.
    if (untrack(() => paletteOpen)) return;
    micEl?.focus({ preventScroll: true });
  });

  /**
   * Abandon a take without submitting it.
   *
   * **The arm goes with it**: a cancel still ends the take at the core - a
   * `dictate_ended` with no words in it - so nothing lands for it, and an arm
   * left standing would ride whatever notice arrives next: words this page's
   * own take never produced.
   */
  function dropTake(): void {
    // The arm lives on the take's OWN box, which may not be the one on screen
    // (a press on seat A, a move to B while the mic opens, Escape).
    const target = lineBox ?? box;
    const local = dictate.take;
    const opening = dictate.opening;
    // **The take's own identity is read before the stop**: cancelling this
    // page's own capture releases it, which clears the take these derive from.
    const localSeat = local !== null ? boxKey(local.seat) : opening ? localTakeSeat : null;
    // **A record handed over from the seat being left is not this page's to
    // cancel**: no local take or open is live, so the stop would name the
    // shown seat while the mark named the record's, leaving them out of step.
    if (localSeat === null && !owns) return;
    const recordTake = composer.take;
    const seat = localSeat ?? recordSeat;
    const recordGeneration =
      recordTake !== null && recordSeat === seat ? (recordTake.generation ?? null) : null;
    // **A local take or open binds only the generation its own start frame
    // named**: a record take still drawn while the capture is live may be an
    // older take's. A record-only cancel binds the record's generation while
    // that take still draws, and a repeated cancel over a take the mark
    // already masks leaves that mark exactly as it was.
    const generation =
      localSeat !== null
        ? startedTake !== null && startedTake.seat === localSeat
          ? startedTake.generation
          : null
        : takeIsCancelled
          ? (cancelledTake?.generation ?? null)
          : recordGeneration;
    target.landing.drop();
    // **The take ended without landing**, so its destination mark goes too.
    target.tookFrom = null;
    // **The record's take outlives the cancel until `dictate_ended`**, and
    // until then every surface reads it through the cancelled identity.
    dictate.act('cancel');
    cancelledTake = { seat, generation };
  }

  /** Abandon a take without submitting it, which the dock's Escape does. */
  function abandon(): void {
    dropTake();
  }

  /**
   * Remember which prompt this reader answered, while the core still lists it.
   *
   * A new answer supersedes the refusal it followed: the reason belonged to the
   * attempt that failed, and left standing it would read as a verdict on this
   * one.
   *
   * **An answer for a prompt that is no longer the one on screen is not this
   * box's to mark.** A vault card marks itself answered once its frame has
   * crossed, and the ask can settle and the next one arrive inside that
   * window; the stale mark would paint the NEXT card as answered until the
   * prompt-change effect cleared it.
   */
  function remember(
    toolId: string | null,
    carried: 'dock' | 'feedback' | 'vault' | null = null,
  ): void {
    if (toolId !== null && askToolId(ask) !== toolId) return;
    // **A vault answer crossing a link that already left `open` is not
    // marked.** The transport can answer its dispatch after the status move,
    // and a mark set then would survive the clear that move already ran.
    if (ownKeyOf(ask)?.startsWith('vault:') === true && connection.status() !== 'open') return;
    box.answered = toolId;
    box.answeredKey = ownKeyOf(ask);
    // **The take whose words the answer carries, at the press** (row
    // d182ae95): the proof is spent when the prompt leaves the record, and a
    // landing that arrives before then owns the box's mark - so the take is
    // read here, not at the leave.
    box.answeredTake =
      carried === 'dock'
        ? box.dockTaken
        : carried === 'feedback'
          ? box.feedbackTaken
          : carried === 'vault'
            ? box.vaultTaken
            : null;
    box.refusal = null;
  }

  /**
   * An answer was marked and then its crossing failed (row d182ae95): the
   * transport took the frame and lost it. The mark comes back off, the
   * spend intent with it, and the card is live to answer again; the reason
   * is the seat's own not-sent notice, so the card does not draw it twice.
   *
   * **The press's own box and prompt key, not the shown seat's**: a switch
   * made before the rejection is not this failure's to touch, and a batch's
   * questions share one tool id, so the key is what tells them apart.
   */
  function answerFailed(pressSeat: SessionSlot, ownKey: string | null): void {
    const at = boxes.held(boxKey(pressSeat));
    if (at === undefined || at.answeredKey !== ownKey) return;
    at.answered = null;
    at.answeredKey = null;
    at.answeredTake = null;
  }

  /**
   * The reader has sent a vault answer - or `null` when the send failed
   * outright. The ending for a sent id belongs to this box even if the
   * crossing is never confirmed, so a late landing of a timed-out answer is
   * drawn as the reader's own; a frame the socket refused to carry is
   * nobody's attempt.
   */
  function attempting(id: string | null): void {
    box.attemptedVault = id;
  }

  /**
   * A held draft's send-back is on its way. The card stands down with the
   * press, so the line where it stood is what tells the reader the press
   * registered and that nothing went to Slack; a refusal replaces it with
   * the reason. (The vault's send-back line rides its own card, which no
   * longer stands down on the press.)
   */
  function sendingBack(): void {
    box.ended = {
      tone: 'q',
      text: 'Sending your feedback to the agent. Nothing was sent.',
    };
  }

  /**
   * **The bar stays while the surface is up, even when the ask leaves**: a
   * hand-off the core resolved elsewhere takes the dock's card with it, and a
   * bare picture with no way back to the chat is a trap. With no ask the bar
   * carries only back-to-chat.
   */
  /**
   * The profile this surface really drives, spelled the way the strip does.
   * **The server's resolved name wins over the row's own.**
   */
  const attachedName = $derived(surface.attachedProfile ?? surface.profile);
  const takeoverTitle = $derived(
    takeoverAsk === null
      ? attachedName === null
        ? 'the browser'
        : `the browser · ${attachedName}`
      : takeoverAsk.request.tab !== null
        ? `browser hand-off · tab ${takeoverAsk.request.tab}`
        : 'browser hand-off',
  );

  /**
   * Why the bar's last send did not leave, drawn in the bar's own line.
   *
   * **The reader is looking at the bar, not the chat behind it**, so the
   * seat's refusal row is invisible exactly when a send fails here. Cleared
   * by typing or the next send, like the take's own line.
   */
  let barRefused = $state<string | null>(null);

  /**
   * The takeover bar's note field.
   *
   * **Held here rather than in the bar** because the push-to-talk key needs
   * the bar's field: it is the only text box above the page, so a press with
   * the caret anywhere on that page begins a take there.
   */
  let barField: HTMLElement | null = null;

  /** The bar's note field, handed over on mount and given back on
   *  teardown. A stable function, so the field's own effect does not re-run
   *  on every render of this box. */
  function keepBarField(el: HTMLElement | null): void {
    barField = el;
  }

  /**
   * Whether the bar drew its take row at the last run: the field comes back
   * when the row goes, and the keyboard with it.
   *
   * **The row is keyed on the record's phase, not on this page's take.** A
   * release leaves the record showing the take transcribing for a drain after
   * the local capture has gone - the field is still replaced by the card
   * there - so a focus driven by `dictate.take` fired while no field existed
   * and never ran again when the record cleared.
   */
  let barRowWas = false;
  $effect(() => {
    const drawn = rowPhase !== null;
    if (barRowWas && !drawn && barLineHolds) {
      // **The field returns with the words**, and a reader who just dictated
      // them is about to type or press Enter; the dock's landing takes the
      // keyboard back the same way.
      void tick().then(() => barField?.focus({ preventScroll: true }));
    }
    barRowWas = drawn;
  });

  /**
   * Done, Not now or feedback: the hand-off's answer, and the takeover comes
   * down. **A failed dispatch is not an answer**: the park stays up so it can
   * be sent again.
   */
  async function takeoverAnswer(ending: 'done' | 'not_now' | 'feedback'): Promise<boolean> {
    if (takeoverAsk === null || !answering) return false;
    const id = takeoverAsk.request.id;
    const source = ending === 'feedback' ? 'feedback' : 'takeover';
    try {
      await connection.dispatch(
        {
          respond_browser_hand_off: {
            key: slot,
            id,
            answer: { ending: { type: ending }, source },
          },
        },
        slot,
      );
    } catch (error) {
      barRefused = 'Not sent - the connection is down.';
      report('the answer was not sent', error);
      return false;
    }
    // A hand-off answered from another view while the frame crossed is not
    // this send's to remember or lower.
    if (takeoverAsk === null || takeoverAsk.request.id !== id) return true;
    remember(id);
    void closeSurface(null, slot);
    return true;
  }

  /**
   * The ask whose answer is crossing. **A second press for the same ask is
   * not another send**: the door and `answering` stay live across the
   * dispatch, and the draft clears only after the await, so two quick presses
   * would send the same words under two uuids.
   */
  let answeredFor = $state<string | null>(null);

  /** Whether the parked ask's answer is crossing: the deck draws it as
   *  working and holds its actions disabled in place. */
  const takeoverSending = $derived(takeoverAsk !== null && answeredFor === takeoverAsk.request.id);

  /** The note goes as a prompt before the ending, so the session reads it beside the answer. */
  async function takeoverAnswerWithText(
    ending: 'done' | 'not_now' | 'feedback',
    text: string,
  ): Promise<void> {
    if (takeoverAsk === null || !answering || answeredFor === takeoverAsk.request.id) return;
    // **The ask the words were written for**, read before the wait: a
    // hand-off answered from another view while the frame crosses is not
    // this send's to answer.
    const answered = takeoverAsk.request.id;
    // **The seat whose bar sent these words**, captured before any wait: the
    // composer swaps `box` on a seat change, and a send names the seat it was
    // made on (the same rule the draft's own send follows).
    const at = box;
    const atKey = boxKey(slot);
    // **The take in the line at the press**, captured before the wait: a
    // landing that arrives while the prompt crosses owns the bar's mark, but
    // the prompt carries the words the line held when the reader sent it.
    const atTake = at.dockTaken;
    const trimmed = text.trim();
    // **Feedback is the words**: an empty one would name a message nobody sent.
    if (ending === 'feedback' && trimmed === '') return;
    answeredFor = answered;
    barRefused = null;
    if (trimmed !== '') {
      const uuid = mintPromptId();
      // The takeover answer is a send this client made, so it carries the
      // column to the foot like the composer's own press.
      echoes.remember(atKey, uuid);
      // **The send owns the line until its crossing answers** (row
      // d182ae95): an ask that leaves meanwhile must not carry in-flight
      // words into the chat's draft. The ask's own id, so another send's
      // settle cannot release this one.
      at.barSending = answered;
      try {
        // **The crossing, not the send.** The dispatch answers once the frame
        // has left; a socket that went while the page still read open refuses
        // here rather than after the bar was cleared.
        // **No images here**: the bar's own field captures no paste and draws
        // no chips, so carrying the chat composer's would send images the
        // reader cannot see on the surface that sends them.
        await connection.dispatch(
          { prompt_under: { key: slot, text: trimmed, attachments: [], uuid, source: 'you' } },
          slot,
        );
      } catch (error) {
        // **Nothing left, so there is nothing to read.** Answering here would
        // tell the session to read a message that never went, and the park
        // would end on words nobody sent; the dock stays live to retry.
        // **Only the crossing that owns the line touches it**: a superseded
        // send's settle must not move a line a newer send holds.
        const owned = at.barSending === answered;
        if (owned) at.barSending = null;
        // The ask may have left while the frame was crossing; its words are
        // still unsent, so the release the leave deferred runs now.
        if (owned && at.releaseOwed === answered) {
          carryBarWords(at);
          at.releaseOwed = null;
        }
        // Another hand-off's send is not this failure's to unmark.
        if (answeredFor === answered) {
          barRefused = 'Not sent - the connection is down.';
          answeredFor = null;
        }
        report('the answer was not sent', error);
        return;
      }
      // **Only the crossing that owns the line touches it**: a superseded
      // send's settle must not move a line a newer send holds.
      const owned = at.barSending === answered;
      if (owned) at.barSending = null;
      // **The words crossed with the prompt**, so the take they came from is
      // spent here exactly as the draft's own send spends it (row d182ae95):
      // the core can miss a landing the connection wrote early, and the record
      // would otherwise re-hand words the reader already sent. Spending here
      // also covers an ending the core refuses or another view resolves.
      if (atTake !== null) at.landing.sent(atKey, atTake);
      if (owned) {
        // **A line still holding exactly what the prompt carried empties
        // whole**; anything said or landed while the frame crossed keeps only
        // its own words, with their marks, for the next send.
        const line = at.dockDraft;
        if (line.trim() === trimmed) {
          at.dockTaken = null;
          at.dockDraft = '';
          at.barLanded = null;
          at.carried = null;
        } else if (line.trimStart().startsWith(trimmed)) {
          at.dockDraft = line.trimStart().slice(trimmed.length).trimStart();
        }
        // The leave's release the crossing deferred runs now; it carries only
        // what the prompt did not take.
        if (at.releaseOwed === answered) {
          carryBarWords(at);
          at.releaseOwed = null;
        }
      }
      if (takeoverAsk === null || takeoverAsk.request.id !== answered) {
        if (answeredFor === answered) answeredFor = null;
        return;
      }
    }
    const sent = await takeoverAnswer(ending);
    if (answeredFor === answered && (!sent || box.answered !== answered)) {
      answeredFor = null;
    }
  }

  /** Back to chat answers nothing: the hand-off stays parked for the next Open. */
  function takeoverBack(): void {
    void closeSurface();
  }

  /** The bar's arrows: the link moves the page through its own history. */
  function takeoverNav(direction: 'back' | 'forward'): void {
    void navigateBrowser(direction);
  }

  /**
   * The failure state's own door: ask the link for the surface again.
   *
   * A stale host record, a dead process or a placement that lost the race is
   * retried here rather than sending the person back to the card; the store
   * decides the phase from the answer, so a second failure draws its own
   * sentence.
   */
  function takeoverRetry(): void {
    // **A page-addressed ask retries by its page.** The number can name a
    // different tab after a host replacement, and that replacement is one of
    // the failures this door recovers from.
    const askedPage = takeoverAsk?.request.target ?? null;
    if (askedPage !== null) {
      void openSurface(surface.profile, slot, null, askedPage);
      return;
    }
    const asked = takeoverAsk?.request.tab ?? null;
    // **A retry does not reopen a dead tab**, the ask's own included: a
    // parked hand-off can outlive the tab it named. Only a tab the current
    // list still names is retried; otherwise the server's current tab is
    // asked for, which is what a fresh host has.
    const rows = surface.tabs?.rows ?? [];
    const named = (tab: number | null): tab is number =>
      tab !== null && rows.some((row) => row.number === tab);
    void openSurface(
      surface.profile,
      slot,
      named(asked) ? asked : named(surface.tab) ? surface.tab : null,
    );
  }

  /**
   * What a prompt's own-words box belongs to: one prompt, not one tool call.
   *
   * A batch of questions rides one tool call - the core reuses its id and
   * advances only the index - so the id alone would leave question one's words
   * in the box question two opens. Not `askToolId`, which backs the comparison
   * that tells an answered prompt from the next and names what the dock
   * dispatches under.
   *
   * A held Slack post carries no tool id and rides its own instead, so two in a
   * row are two prompts: the dock has rows and a mark, and a shared key would
   * carry the one draft's mark onto the next.
   */
  function ownKeyOf(current: ReturnType<typeof pendingAsk>): string | null {
    if (current === null) return null;
    if (current.kind === 'permission') return `permission:${current.request.toolId}`;
    if (current.kind === 'question') {
      return `question:${current.request.toolId}:${String(current.request.index)}`;
    }
    if (current.kind === 'browser_hand_off') return `handoff:${current.request.id}`;
    if (current.kind === 'terminal_hand_off') return `terminal:${current.request.id}`;
    if (current.kind === 'settings_write') return `settings:${current.request.id}`;
    if (current.kind === 'vault' || current.kind === 'vault_batch') {
      return `vault:${current.request.id}`;
    }
    return `slack:${current.request.id}`;
  }

  /**
   * What the prompt is waiting on, which is how an answer is told apart from the
   * next one.
   *
   * A tool id for a permission and a question, and the draft's own id for a held
   * post: it is answered by that id rather than by a tool call, and it is what
   * tells a refusal about this draft from one about the next.
   */
  function askToolId(current: ReturnType<typeof pendingAsk>): string | null {
    if (current === null) return null;
    if (
      current.kind === 'slack_draft' ||
      current.kind === 'browser_hand_off' ||
      current.kind === 'terminal_hand_off' ||
      current.kind === 'document_hand_off' ||
      current.kind === 'settings_write' ||
      current.kind === 'vault' ||
      current.kind === 'vault_batch'
    ) {
      return current.request.id;
    }
    return current.request.toolId;
  }
</script>

<div class="comp">
  {#if takeoverUp}
    <TakeoverBar
      title={takeoverTitle}
      reason={takeoverAsk?.request.reason ?? null}
      namedTab={takeoverAsk?.request.tab ?? null}
      bind:notes={box.dockDraft}
      take={effectiveTake}
      phase={rowPhase}
      {wire}
      silent={silentLine}
      nav={surface.nav}
      onabandon={abandon}
      {dictate}
      onpress={() => {
        // **The bar's own mic is the composer's destination too.** A press
        // here clears a destination an earlier press left behind.
        pressedFrom = null;
      }}
      {dictation}
      takeline={barRefused !== null ? { tone: 'bad', text: barRefused } : takeoverLine}
      sending={takeoverSending}
      opening={openingShown}
      field={keepBarField}
      ondismiss={() => {
        // **Only a line that is there is dismissed.** Typing with no take
        // line must not clear one the reader already typed away, or a
        // composer notice can come back when the takeover lowers.
        barRefused = null;
        if (box.dictateLine !== null) box.dismissed = box.dictateLine.text;
      }}
      ondone={answering ? (text: string) => void takeoverAnswerWithText('done', text) : null}
      onnotnow={answering ? (text: string) => void takeoverAnswerWithText('not_now', text) : null}
      onback={takeoverBack}
      onnav={takeoverNav}
      onfeedback={barLineHolds
        ? (text: string) => void takeoverAnswerWithText('feedback', text)
        : null}
      onretry={surface.phase === 'failed' ? takeoverRetry : null}
    />
  {/if}

  <!-- The controls every body row that takes typing carries: the mic, the stop
       while a turn runs, and the send once there is something to send. One
       copy, because the field and a take's card are the same row. -->
  {#snippet ctls()}
    <span class="ctls">
      {#if dictation}
        <DictateControl
          {dictate}
          onpress={() => {
            fromMic = true;
            // **The composer's own mic is the composer's destination.** A
            // press here clears a destination an earlier press left behind: a
            // refused send-back press must not decide where these words go.
            pressedFrom = null;
          }}
          element={(el: HTMLElement | null) => {
            micEl = el;
          }}
        />
      {/if}
      <!-- Keyed by the seat: the voice switch belongs to the seat the box
           shows, and moving seats turns the old one off rather than leaving a
           listener behind. -->
      {#if voice}
        {#key boxKey(slot)}
          <VoiceControl {connection} {slot} />
        {/key}
      {/if}
      {#if running}
        <button class="stop" type="button" title="stop" aria-label="stop" onclick={stop}>
          <Icon name="stop" />
        </button>
      {/if}
      {#if filled}
        <button class="send" type="button" title="send" aria-label="send" onclick={send}>
          <Icon name="send" />
        </button>
      {/if}
    </span>
  {/snippet}

  <!-- The composer's own body: the notice above, and one row holding the field
       or the take that replaced it. The keys ride that row as a pointer's own
       detail - a finger never sees them - which is the width the band could not
       spare for a second row. -->
  {#snippet fieldBody()}
    {#if line !== null && effectiveTake === null}
      <!-- The row is a live region so a refused paste's line is announced,
           not only drawn. -->
      <div class="notice {line.tone}" role="status">{line.text}</div>
    {/if}
    {#if box.attachments.length > 0}
      <!-- The images the draft carries, above the words they go with: one
           chip per paste, each drawing its own state - reading, ready with
           the picture, or the refusal named. A chip leaves with its control,
           or with the prompt it was sent in. -->
      <div class="pastes">
        {#each box.attachments as image (image.id)}
          <AttachmentChip
            {image}
            onremove={(fromKeyboard) => {
              box.removeAttachment(image.id);
              // **The line about the images goes with the image it named.**
              // The command refusal says to remove the image, the count line
              // names a paste the reader is fixing; a line left over an
              // action already taken reads as one that did not work.
              box.pasteLine = null;
              // **The chip and its button go with the press**, so a keyboard
              // removal hands the keyboard back to the field rather than
              // dropping it on the body.
              if (fromKeyboard) (field ?? inputBox)?.focus();
            }}
          />
        {/each}
      </div>
    {/if}
    <!-- `tabindex="-1"` so the row can take the keyboard when a chip is
         removed while a take has replaced the field: focus going back to the
         page top is the alternative. -->
    <div class="line" class:takeline={fieldPhase !== null} tabindex="-1" bind:this={inputBox}>
      {#if fieldPhase !== null}
        <!-- **The take is the body's own row.** The words would be typed into
             this row, so they arrive on it: nothing is added and nothing moves
             when a take starts or ends, the controls ride it, and the band's
             ring carries the state. -->
        <TakeCard
          take={effectiveTake}
          {wire}
          phase={fieldPhase}
          oncancel={dropTake}
          spread
          silent={silentLine}
        />
      {:else}
        <!-- The list belongs to the field rather than being a surface the reader
         Tabs into: the field keeps focus and points at the marked row. The
         combobox role is not available here - ARIA allows it on an input,
         not on a textarea - so this is the textbox-and-controlled-listbox
         shape, which is what a multi-line composer can validly be. -->
        <Field
          editor="composer"
          class="txt"
          name="draft"
          placeholder="Type a message..."
          aria={{
            autocomplete: 'list',
            controls: list === null ? undefined : LIST_ID,
            activeDescendant: list === null ? undefined : rowId(list, box.marked),
          }}
          bind:value={box.draft}
          {oninput}
          onkeydown={onkey}
          {onpaste}
          field={(el: HTMLElement | null) => {
            field = el;
          }}
        />
      {/if}
      {#if filled && fieldPhase === null}
        <span class="hints"><kbd>Shift</kbd> <kbd>Enter</kbd> newline</span>
        <span class="hints"><kbd>Enter</kbd> send</span>
      {/if}
      {@render ctls()}
    </div>
  {/snippet}

  <div
    class="surf"
    class:rec={ring === 'rec'}
    class:tr={ring === 'tr'}
    class:done={ring === 'done'}
    class:load={ring === 'load'}
    class:err={blocker !== null && blocker.bad}
    inert={takeoverUp}
  >
    <!-- The open, said on the band rather than in a line: a line that comes
         with it moves the composer (the maintainer, in the #2159 look), and the band is
         what carries the state anyway. One status per state, not per frame. -->
    {#if ring === 'load'}
      <span class="sr" role="status">opening the microphone</span>
    {/if}
    <!-- **The live row is the card's own first line, whatever the body draws.**
         The seat's figures and its segments stay on screen while a prompt, a
         take or a blocked line holds the slot below, so the context is never
         something the reader has to press for. -->
    <LiveRow
      info={pinnedRow.of(seatKey)}
      {slot}
      sessionless={refused !== null}
      ask={askChip}
      draft={draftChip}
      onask={swapToAsk}
      ondraft={swapToDraft}
    />
    <div class="slot">
      {#if blocker !== null}
        <!-- Keyed on the live-region line so crossing into an announced hold
             (waking -> reading) inserts a fresh node rather than adding role
             to an existing one, which screen readers do not reliably announce. -->
        {#key blocker.status === true ? blocker.line : null}
          <Hold
            line={blocker.line}
            sub={blocker.sub}
            bad={blocker.bad}
            shimmer={blocker.shimmer}
            status={blocker.status ?? false}
          />
        {/key}
      {:else if dockAsk !== null}
        <!-- **The ask stays mounted under the reader's draft.** The chip on
           the live row swaps the body; the dock is hidden rather than
           unmounted, because its toggled set and marked row are its own state
           and a remount would lose what the reader had already chosen. -->
        <div class="ask-body" class:covered={box.draftOpen}>
          <!-- Keyed on the prompt, so a batch's next question is a fresh dock:
             the wire's option ids are positional, so a mark or a toggle left
             over from the question before is a valid answer to the one after,
             and the core accepts it. A repaint of the same prompt keeps its
             key, so a frame arriving clears nothing the reader has turned
             on. -->
          {#key ownKeyOf(dockAsk)}
            <Dock
              ask={dockAsk}
              ownKey={ownKeyOf(dockAsk)}
              {slot}
              {connection}
              depth={seat.pendingDepth}
              notice={box.refusal}
              take={effectiveTake}
              {wire}
              bind:notes={box.dockDraft}
              bind:feedback={box.feedbackDraft}
              bind:feedbackOpen={box.feedbackOpen}
              bind:vaultNote={box.vaultDraft}
              bind:vaultNoteOpen={box.vaultOpen}
              vaultLand={box.vaultLanded}
              bind:ownOpen={dockOpen}
              land={box.dockLanded}
              feedbackLand={box.feedbackLanded}
              carried={box.carried}
              onanswer={remember}
              onanswerfailed={answerFailed}
              onattempt={attempting}
              onabandon={abandon}
              onsending={sendingBack}
              onmic={(from: 'dock' | 'feedback' | 'vault') => {
                pressedFrom = from;
                // **A press on the send-back mic means the send-back box.**
                // Its field is open under the press, and the words land there:
                // the bound prop can lag a frame behind the press on a fresh
                // mount, so the landing reads the same intent the press stated.
                if (from === 'feedback') box.feedbackOpen = true;
                if (from === 'vault') box.vaultOpen = true;
              }}
              {dictate}
              tookFrom={box.tookFrom}
              {sendPhase}
              {paletteOpen}
              {dictation}
              silent={silentLine}
              takeline={box.dictateLine}
              visible={!box.draftOpen}
              answered={box.answeredKey !== null &&
                box.answeredKey === ownKeyOf(dockAsk) &&
                box.refusal === null}
            />
          {/key}
        </div>
        {#if box.draftOpen}
          {@render fieldBody()}
        {/if}
      {:else}
        {#if seat.lifecycle === 'AuthRequired'}
          <div class="hint login">
            Authentication required
            <span class="sub">{SIGN_IN_FALLBACK}</span>
          </div>
        {/if}
        {@render fieldBody()}
      {/if}
    </div>
    <!-- The list is the card's own popover, not a lane of the bar: it hangs
         above the card, so opening one never moves the band's height. -->
    {#if list !== null && blocker === null && (dockAsk === null || box.draftOpen)}
      <Autocomplete offer={list} marked={box.marked} onpick={pick} />
    {/if}
  </div>
  <!-- The panel is a popover OVER the surface, not a lane of it: it hangs off
       `.comp`, as it did before the surface existed. Anything drawn inside the
       surface's box rides its lanes' clipping, and this is the one piece here
       that leaves the box entirely. -->
  {#if dictate.panel}
    <DictationPanel
      {connection}
      axes={seatAxes}
      {defaults}
      bind={composer.bind}
      mode={composer.mode}
      device={seatDevice}
      anchor={inputBox}
      onaxes={setAxes}
      ondevice={setDevice}
      onclose={() => {
        dictate.panel = false;
        // The keyboard goes back where Escape puts it, so closing by the
        // button is not a dead end for a keyboard reader.
        field?.focus();
      }}
    />
  {/if}
</div>
