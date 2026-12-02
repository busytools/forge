<script lang="ts">
  import type { HomeRead } from '../home/live';
  import { reasonOf, remove } from '../biometric';
  import { readDeviceGate, type DeviceGate } from '../biometric/device';
  import { VAULT_PURPOSE } from '../biometric/vault';
  import {
    enrolVault,
    enrolmentIdIfMinted,
    forgetVaultMaterial,
    forgetVaultRotation,
    releaseVaultMaterial,
    unlockVault,
  } from '../biometric/vault-enrolment';
  import { watchModels } from '../models/live';
  import { boxKey } from '../composer/box.svelte';
  import type { Command } from '../protocol';
  import { goTo, holdRoute, lastSeat, type Route } from '../routes';
  import { voiceFor } from '../voice/registry';
  import { connectionPort } from '../voice/voice.svelte';
  import type { Connection } from '../socket';
  import type { SettingsDocument, SettingsEditRequest, SettingsKey } from '../wire/settings';
  import type { ActivateState, InstallState, SpeakingWire } from '../wire/models';
  import ConfirmDialog from '../components/ConfirmDialog.svelte';
  import SettingsBody from './SettingsBody.svelte';
  import VaultUnlockDialog from './VaultUnlockDialog.svelte';
  import { settingsFrame } from './frame';
  import { previewNext } from './preview';
  import {
    addEntry,
    dirtyCount,
    editRequests,
    emptyDraft,
    findKey,
    removeEntry,
    restartKeys,
    setEntryValue,
    setValue,
    undoRemove,
  } from './editor';
  import type { Draft } from './editor';

  /**
   * The settings route: it draws the document the server pushed and, in edit
   * mode, batches its changes into one save.
   *
   * **The draft has a baseline.** A push while the draft is dirty is another
   * writer's, not this page's: the draft and the fingerprint it was built
   * against are kept and a conflict is drawn, rather than rebasing the edits
   * onto a file the reader never saw. A save carries the baseline, and only
   * the acknowledgement for that save's own `id` clears the draft.
   */
  let { connection, home, mark }: { connection: Connection; home: HomeRead; mark: string | null } =
    $props();

  const frame = $derived($settingsFrame);
  const cliVersion = $derived(home.wire?.cli_version?.installed ?? null);
  const frameFingerprint = $derived(frame.status === 'ready' ? frame.document.fingerprint : null);

  type EntryTarget = {
    area: string;
    group: string;
    path: string;
    label: string;
    parent: string | null;
  };
  /** What leaving a dirty draft means on this page. */
  type Then = 'stop-editing' | 'back' | 'reload' | { route: Route };
  /** The one confirm the page has open. */
  type Pending = { kind: 'remove'; entry: EntryTarget } | { kind: 'discard'; then: Then };

  let selected = $state<string | null>(null);
  /** This client's own gate state, read once when the page opens. */
  let device = $state<DeviceGate>({ outcome: 'reading' });

  /** The vault unlock dialog the card's press opened, and its own state. */
  let dialog = $state<null | 'unlock' | 'enrol'>(null);
  let dialogBusy = $state(false);
  let dialogReason = $state<string | null>(null);
  /** Whether the dialog opens already asking for the gesture (an enrolled, capable client). */
  let dialogGesture = $state(false);
  /** A close through the dialog's own buttons, waiting on its entry's pop. */
  let vaultClosing = false;

  function refreshDevice(): void {
    void readDeviceGate().then((read) => (device = read));
  }

  $effect(() => {
    refreshDevice();
  });

  // **The dialog is an overlay, so it takes a history entry** (rule 22): the
  // hardware Back closes it rather than leaving the page under it. The page
  // already places one entry per dialog; the vault unlock rides that
  // machinery so one pop settles whichever dialog is open.
  function openDialog(kind: 'unlock' | 'enrol', startGesture = false): void {
    dialog = kind;
    dialogGesture = startGesture;
    dialogReason = null;
    if (!dialogEntry) {
      history.pushState({ ...heldState(), forgeSettingsDialog: true }, '', location.href);
      dialogEntry = true;
    }
  }

  function closeDialog(): void {
    dialog = null;
    dialogGesture = false;
    dialogReason = null;
    if (!dialogEntry) return;
    vaultClosing = true;
    history.back();
  }

  /** The card's one press: unlock an existing enrolment, or write a row. */
  function vaultAction(action: 'enrol' | 'unlock'): void {
    if (home.wire?.vault?.locked === false) {
      if (action === 'enrol') void enrolDevice();
      return;
    }
    if (action === 'unlock') {
      // **The press goes straight to what will satisfy it.** An enrolled
      // client on a capable device opens the dialog already asking for the
      // gesture - the choice screen asked the person a question the client
      // could answer (the maintainer, 2026-11-25). Everything else opens on the password
      // with the reason it is being asked.
      if (device.outcome === 'enrolled' && biometricOf(device)) {
        openDialog('unlock', true);
        return;
      }
      openDialog('unlock');
      dialogReason =
        device.outcome === 'unavailable'
          ? 'this device cannot use a gesture; enter the vault password'
          : biometricOf(device)
            ? 'this client is not enrolled; enter the vault password or enrol it first'
            : 'this device cannot use a gesture; enter the vault password';
      return;
    }
    openDialog(action);
  }

  /**
   * Enrol this client. **This is the only enrolment path**: nothing enrols on
   * an unlock frame, because that frame reaches every connected client and
   * would let a revoked device re-register. The vault is open when this runs;
   * the dialog opened it when it was not.
   */
  /** Whether the gate's gesture is biometric, from a state that knows. */
  function biometricOf(gate: DeviceGate): boolean {
    return gate.outcome === 'ready' || gate.outcome === 'enrolled' ? gate.biometric : true;
  }

  /** Whether the gate can be asked for a gesture at all. **An unavailable
   *  one cannot** - no biometric enrolled, a probe that failed, an unsigned
   *  build - and the dialog opens on the password instead. */
  function gestureOf(gate: DeviceGate): boolean {
    return gate.outcome !== 'unavailable';
  }

  async function enrolDevice(): Promise<void> {
    // **One press at a time**: a second press interleaved with the first
    // could store a gate key and then lose the write, leaving a key that
    // opens nothing.
    if (device.outcome === 'enrolling') return;
    // **The previous state comes back if the vault relocked under the press**:
    // an enrolled client must not be redrawn as "not enrolled", and a dialog
    // already open must not take a second entry.
    const previous = device;
    device = { outcome: 'enrolling' };
    const result = await enrolVault(connection);
    if (result.outcome === 'enrolled') {
      device = { outcome: 'enrolled', biometric: biometricOf(previous) };
      return;
    }
    if (result.outcome === 'no_material') {
      device = previous;
      if (dialog === null) openDialog('enrol');
      // **Null is a locked session or an unlocked one with nothing to seal.**
      // The live lock state says which, so the card never claims a lock it
      // cannot prove; either way the unlock dialog is the way back. Set after
      // the open, because opening a fresh dialog clears any earlier reason.
      dialogReason =
        home.wire?.vault?.locked === false
          ? 'the vault session has no enrolment material to hand over; retry'
          : 'the vault locked again; unlock it to enrol';
      return;
    }
    if (result.outcome === 'unchanged') {
      // **The gate refused without touching the record or the marker.** An
      // enrolled client keeps its own state - including the "server has no
      // row" line - and carries the gate's sentence as a note beside the row;
      // a client that was not enrolled draws the reason and the press. A
      // dialog already open over the press keeps the reason in it.
      device =
        previous.outcome === 'enrolled'
          ? { ...previous, note: result.reason }
          : { outcome: 'failed', reason: result.reason };
      if (dialog !== null) dialogReason = result.reason;
      return;
    }
    device =
      result.outcome === 'unavailable'
        ? { outcome: 'unavailable', reason: result.reason }
        : { outcome: 'failed', reason: result.reason };
  }

  /** The gesture the dialog leads with: release the material, then unlock. */
  async function gestureUnlock(): Promise<void> {
    if (dialogBusy) return;
    dialogBusy = true;
    dialogReason = null;
    try {
      const released = await releaseVaultMaterial(connection);
      if (released.outcome === 'released') {
        const answer = await unlockVault(connection, { released: released.material });
        if (answer.outcome === 'unlocked') {
          closeDialog();
          return;
        }
        dialogReason = answer.reason;
        return;
      }
      dialogReason =
        released.outcome === 'not_enrolled'
          ? 'this device has nothing enrolled; use the password'
          : released.reason;
    } catch (why) {
      dialogReason = reasonOf(why);
    } finally {
      dialogBusy = false;
    }
  }

  /** The dialog's password path: unlock, then finish what the press began. */
  async function submitVaultPassword(password: string, code: string): Promise<void> {
    if (dialogBusy) return;
    dialogBusy = true;
    dialogReason = null;
    try {
      const answer = await unlockVault(connection, { password, two_factor: code });
      if (answer.outcome === 'refused') {
        dialogReason = answer.reason;
        return;
      }
      if (dialog === 'enrol') {
        // **The dialog stays open through the enrol.** Closing it first and
        // reopening on a relocked vault raced its own history pop and left a
        // dialog with no entry behind it; a failure closes with its reason on
        // the card, a relock keeps the dialog with the reason in it.
        await enrolDevice();
        if (device.outcome !== 'enrolling' && dialogReason === null) closeDialog();
        return;
      }
      closeDialog();
    } catch (why) {
      dialogReason = reasonOf(why);
    } finally {
      dialogBusy = false;
    }
  }
  let editing = $state(false);
  let draft = $state<Draft>(emptyDraft());
  let saving = $state(false);
  let savingId = $state<number | null>(null);
  /** The file fingerprint the draft was built against. */
  let baseline = $state<string | null>(null);
  /** A foreign push's fingerprint, while the draft is dirty. */
  let conflict = $state<string | null>(null);
  let refusal = $state<{
    reason: 'stale' | 'invalid' | 'refused' | 'io';
    message: string;
    keyPath: string | null;
  } | null>(null);
  let restart = $state<string[]>([]);
  let saved = $state(false);
  /** The save waiting for its reload push, for the restart banner. */
  let saveContext = $state<{
    document: SettingsDocument;
    requests: SettingsEditRequest[];
    from: string;
  } | null>(null);
  let pending = $state<Pending | null>(null);
  /** The added entry whose first field takes the keyboard. */
  let focusAdd = $state<string | null>(null);
  let nextId = 1;
  let timer: ReturnType<typeof setTimeout> | null = null;

  const dirty = $derived(dirtyCount(draft));

  /** The models read, watched only while this page is open. */
  let models = $state<{
    speaking: SpeakingWire | null;
    install: InstallState;
    activate: ActivateState;
    busy: boolean;
  }>({ speaking: null, install: { state: 'idle' }, activate: { state: 'idle' }, busy: false });
  /** The core's own words for a refused speaking action. */
  let speakingRefusal = $state<string | null>(null);
  /** The preview this page asked for: its row and where it is - working until
   * the first chunk sounds, playing while it does, failed when the core names
   * a failure. `ignored` is the failure already on screen when the press
   * landed, so a stale one does not flash the fresh press as failed. */
  let speakingPreview = $state<{
    voice: string;
    phase: 'working' | 'playing' | 'failed';
  } | null>(null);
  let ignoredPreviewFailure = $state<string | null>(null);
  /** The clips that had started when the press landed: the stopped clip is
   * still `playing` for a moment, and must not mark the new press. */
  let previewStarted = $state(0);
  const seat = $derived($lastSeat);
  const seatVoice = $derived(
    seat === null ? null : voiceFor(boxKey(seat), connectionPort(connection, seat)),
  );

  // The settings route holds no composer, so the seat's cached voice is
  // pumped here while the page is open: a preview's frames play now rather
  // than waiting for the session page to return and playing stale.
  $effect(() => {
    const at = seat;
    if (at === null) return;
    const voice = voiceFor(boxKey(at), connectionPort(connection, at));
    const held = connection.store({ session: at });
    return held?.value.subscribe(() => voice.pump());
  });
  const speaking = $derived(models.speaking);
  /** The saved voice, off the settings document: a save's reload push moves
   * this without a second read of the models snapshot. */
  const savedVoice = $derived.by(() => {
    if (frame.status !== 'ready') return models.speaking?.voice ?? null;
    const key = findKey(frame.document, 'tts.voice');
    return key?.value.kind === 'string' ? key.value.text : null;
  });
  /** The staged choice while there is one, else the saved value. */
  const speakingVoice = $derived(
    typeof draft.values['tts.voice'] === 'string' ? draft.values['tts.voice'] : savedVoice,
  );
  /** The saved `[tts] enabled`: the core's install and switch gates read the
   * file, so the card follows the file while the running role may differ
   * until a restart takes the edit. */
  const savedSpeakingEnabled = $derived.by(() => {
    if (frame.status !== 'ready') return models.speaking?.enabled ?? false;
    const key = findKey(frame.document, 'tts.enabled');
    return key?.value.kind === 'bool'
      ? key.value.text === 'true'
      : (models.speaking?.enabled ?? false);
  });

  // The speaking card is the only reader of the models subject here, so the
  // subscription lives only while its area is open - a page left on accounts
  // asks forge for nothing it draws.
  $effect(() => {
    if (selected !== 'voice') return;
    const open = connection;
    return watchModels(open).subscribe((read) => {
      const wire = read.wire;
      models = {
        speaking: wire?.speaking ?? null,
        install: wire?.install ?? { state: 'idle' },
        activate: wire?.activate ?? { state: 'idle' },
        busy:
          wire !== null &&
          (wire.install.state === 'downloading' || wire.activate.state === 'activating'),
      };
    });
  });

  $effect(() => {
    const stop = connection.onMessage((message) => {
      if (message.kind === 'error' && message.what === 'dispatch') {
        speakingRefusal = message.why;
      }
    });
    return stop;
  });

  /** The preview's phases follow the two things that answer them: the
   * playback's own `playing`, and a failure the core or the socket named.
   * The transitions live in `previewNext` where the tests can drive them. */
  $effect(() => {
    const held = speakingPreview;
    if (held === null) return;
    const failure = speaking?.preview_error ?? speakingRefusal;
    if (failure === null) ignoredPreviewFailure = null;
    // A clip the press stopped can still read as playing for a moment; only
    // a clip that began after the press is the pressed voice sounding.
    const playing = (seatVoice?.started ?? 0) > previewStarted && seatVoice?.state === 'speaking';
    const next = previewNext(held, playing, failure, ignoredPreviewFailure);
    if (next !== held) speakingPreview = next;
  });

  /** The failure the previewed row draws: the same words the card would,
   * in place on the row the press belongs to. */
  const previewFailure = $derived(
    speakingPreview?.phase === 'failed' ? (speaking?.preview_error ?? speakingRefusal) : null,
  );

  function speakingAct(command: Command): void {
    speakingRefusal = null;
    try {
      void connection.dispatch(command);
    } catch (why) {
      // A dispatch with no open socket throws before anything is sent; that
      // belongs on the card beside a refusal, not in the console.
      speakingRefusal = why instanceof Error ? why.message : String(why);
    }
  }

  /** One preview at a time: the clip sounding now stops and its queued
   * buffers go, so the pressed voice is heard as its first chunk arrives
   * rather than behind the clip already playing. The audio device is woken in
   * this same gesture, so the platform cannot leave it suspended. */
  function startPreview(id: string): void {
    if (seat === null) return;
    seatVoice?.unlock();
    seatVoice?.stop();
    previewStarted = seatVoice?.started ?? 0;
    ignoredPreviewFailure = speaking?.preview_error ?? speakingRefusal;
    speakingPreview = { voice: id, phase: 'working' };
    speakingAct({ voice_preview: { key: seat, voice: id } });
  }

  function stopPreview(): void {
    seatVoice?.stop();
    speakingPreview = null;
  }

  /** Stage the voice choice as this page's own edit, written by its Save. */
  function chooseVoice(id: string): void {
    if (frame.status !== 'ready') return;
    const key = findKey(frame.document, 'tts.voice');
    if (key === null) return;
    if (!editing) toggleEditing();
    setValue(draft, key, id);
  }

  /** The bar's one claim, in strict precedence: refusal, conflict, saving,
   *  saved, idle. There is one slot, so two can never be drawn at once. */
  type Claim =
    | { kind: 'idle' }
    | { kind: 'saving' }
    | { kind: 'saved' }
    | { kind: 'conflict' }
    | { kind: 'refusal'; reason: 'stale' | 'invalid' | 'refused' | 'io'; message: string };

  const claim = $derived.by((): Claim => {
    if (refusal !== null)
      return { kind: 'refusal', reason: refusal.reason, message: refusal.message };
    if (conflict !== null) return { kind: 'conflict' };
    if (saving) return { kind: 'saving' };
    if (saved) return { kind: 'saved' };
    return { kind: 'idle' };
  });

  function clearTimer(): void {
    if (timer !== null) clearTimeout(timer);
    timer = null;
  }

  function discard(): void {
    draft = emptyDraft();
    refusal = null;
    conflict = null;
    saved = false;
    // An added entry that is gone takes its focus claim with it.
    focusAdd = null;
  }

  // **A push while the draft is dirty does not rebase it.** The draft was
  // built from one file, and folding a second writer's change under it would
  // silently drop whichever edit loses. A clean draft simply takes the new
  // baseline.
  $effect(() => {
    const held = $settingsFrame;
    if (held.status !== 'ready' || !editing) return;
    const fingerprint = held.document.fingerprint;
    if (saving) return;
    // A push after a save carries the restart-class keys it landed.
    if (saveContext !== null && fingerprint !== saveContext.from) {
      restart = restartKeys(saveContext.document, held.document, saveContext.requests);
      saveContext = null;
    }
    if (dirty) {
      // **A foreign push clears the saved flash before it draws.** The flash
      // is the last save's claim; a conflict is this file's, and the bar has
      // one slot, so "saved" must not outlive the push that contradicted it.
      if (baseline !== null && fingerprint !== baseline) {
        conflict = fingerprint;
        saved = false;
      }
      return;
    }
    baseline = fingerprint;
    conflict = null;
  });

  // **Only this save's answer clears the draft.** A push is not proof that
  // the save landed - another client's save pushes too - so the `id` the
  // server echoes is what says which request an answer belongs to.
  $effect(() => {
    const stop = connection.onMessage((message) => {
      if (message.kind === 'settings_saved') {
        if (message.id !== savingId) return;
        saving = false;
        savingId = null;
        clearTimer();
        // The push may already have landed while the answer was in flight;
        // otherwise the next push carries the restart list.
        const held = frame;
        if (
          saveContext !== null &&
          held.status === 'ready' &&
          held.document.fingerprint !== saveContext.from
        ) {
          restart = restartKeys(saveContext.document, held.document, saveContext.requests);
          saveContext = null;
        }
        draft = emptyDraft();
        refusal = null;
        conflict = null;
        saved = true;
        focusAdd = null;
        baseline = frameFingerprint;
        return;
      }
      if (message.kind === 'settings_refused') {
        if (message.id !== savingId) return;
        saving = false;
        savingId = null;
        clearTimer();
        // **A refused save wrote nothing.** Its context must not survive to
        // colour a later push as "saved. these need a server restart".
        saveContext = null;
        refusal = {
          reason: message.reason,
          message: message.message,
          keyPath: message.key_path ?? null,
        };
      }
    });
    return () => {
      stop();
      clearTimer();
    };
  });

  // Saved is a moment rather than a state: the bar says it for a few seconds.
  $effect(() => {
    if (!saved) return;
    const id = setTimeout(() => (saved = false), 4_000);
    return () => clearTimeout(id);
  });

  // **One owner of the page's history.** Android's Back closes a dirty
  // draft with a confirm, and a dialog takes an entry of its own so Back
  // closes it; two popstate listeners would answer each other's pops (a
  // cancel reopened the dialog for ever), so this page places and settles
  // every entry it pushes.
  // `$state`, because the effects below must re-run when an entry comes or
  // goes: an acknowledgement landing while a dialog is open clears the draft
  // without changing `dirty` again, and a plain `let` would strand the leave
  // callback.
  let draftEntry = $state(false);
  let dialogEntry = $state(false);
  /** A dialog button's answer, waiting on the entry its own pop removes. */
  let settle: 'confirm' | 'cancel' | null = null;
  let droppingDraft = false;
  let afterDrop: (() => void) | null = null;
  /** What to do once the draft's entry is off the stack. */
  let leave: (() => void) | null = null;

  function heldState(): Record<string, unknown> {
    const held: unknown = history.state;
    return typeof held === 'object' && held !== null ? (held as Record<string, unknown>) : {};
  }

  function pushDraftEntry(): void {
    history.pushState({ ...heldState(), forgeSettingsDraft: true }, '', location.href);
    draftEntry = true;
  }

  /** Drop the draft's entry, then do what the drop was holding up. */
  function dropDraftEntry(after?: () => void): void {
    if (!draftEntry) {
      after?.();
      return;
    }
    droppingDraft = true;
    afterDrop = after ?? null;
    history.back();
  }

  function openPending(next: Pending): void {
    pending = next;
    history.pushState({ ...heldState(), forgeSettingsDialog: true }, '', location.href);
    dialogEntry = true;
  }

  /** A dialog's answer; the pop that removes its entry runs it. */
  function settlePending(answer: 'confirm' | 'cancel'): void {
    if (!dialogEntry) {
      runPending(answer);
      return;
    }
    settle = answer;
    history.back();
  }

  function runPending(answer: 'confirm' | 'cancel'): void {
    const held = pending;
    pending = null;
    if (held === null || answer === 'cancel') return;
    if (held.kind === 'remove') {
      removeEntry(draft, held.entry.area, held.entry.group, held.entry.path, held.entry.label);
      return;
    }
    finish(held.then);
  }

  // The dirty draft keeps one entry; it is dropped the moment nothing is
  // unsaved, so a stray entry does not swallow the next Back.
  $effect(() => {
    if (editing && dirty > 0) {
      if (!draftEntry && !dialogEntry) pushDraftEntry();
      return;
    }
    if (draftEntry && !dialogEntry && !droppingDraft) {
      const after = leave;
      leave = null;
      dropDraftEntry(after ?? undefined);
    }
  });

  $effect(() => {
    const onPop = (): void => {
      if (droppingDraft) {
        droppingDraft = false;
        draftEntry = false;
        const after = afterDrop;
        afterDrop = null;
        after?.();
        return;
      }
      if (vaultClosing) {
        // The vault dialog's own buttons closed it; its entry is off.
        vaultClosing = false;
        dialogEntry = false;
        return;
      }
      if (settle !== null) {
        const answer = settle;
        settle = null;
        dialogEntry = false;
        runPending(answer);
        return;
      }
      if (pending !== null) {
        // Back closed the dialog; cancelling is what Back means.
        dialogEntry = false;
        runPending('cancel');
        return;
      }
      if (dialog !== null) {
        // Back closed the vault unlock; cancelling is what Back means.
        dialog = null;
        dialogReason = null;
        dialogEntry = false;
        return;
      }
      if (editing && dirty > 0) {
        // Back tried to leave with changes: keep the reader here and ask.
        draftEntry = false;
        pushDraftEntry();
        openPending({ kind: 'discard', then: 'back' });
        return;
      }
      draftEntry = false;
    };
    addEventListener('popstate', onPop);
    return () => removeEventListener('popstate', onPop);
  });

  // A programmatic move - a notification's Open - is the page's to refuse
  // while a draft is unsaved; it asks, then forces the move on a confirm.
  $effect(() => {
    if (!editing || dirty === 0) return;
    return holdRoute((route) => {
      if (pending !== null) return false;
      begin({ route });
      return false;
    });
  });

  function save(): void {
    if (frame.status !== 'ready' || dirty === 0 || saving || conflict !== null) return;
    const document = frame.document;
    const requests = editRequests(draft, document);
    if (requests.length === 0) return;
    const wire = requests.map((request) => ({
      area: request.area,
      key_path: request.keyPath,
      pattern: request.pattern,
      op: request.op,
      ...(request.op === 'set' || request.op === 'add' ? { value: request.value } : {}),
    }));
    const sentFrom = baseline ?? document.fingerprint;
    const id = nextId;
    nextId += 1;
    const sent = connection.settingsEdit?.(sentFrom, wire, id) ?? false;
    if (!sent) {
      refusal = {
        reason: 'refused',
        message: 'the connection is not open, so nothing was sent',
        keyPath: null,
      };
      return;
    }
    saving = true;
    savingId = id;
    refusal = null;
    saved = false;
    saveContext = { document, requests, from: sentFrom };
    clearTimer();
    timer = setTimeout(() => {
      timer = null;
      if (!saving) return;
      saving = false;
      savingId = null;
      // An unanswered save must not colour the next push as its own.
      saveContext = null;
      refusal = {
        reason: 'refused',
        message: 'no answer arrived after the save; the server did not say whether it wrote',
        keyPath: null,
      };
    }, 5_000);
  }

  /** Leave edit mode, navigate or reload - through one confirm when dirty. */
  function begin(then: Then): void {
    if (dirty) {
      openPending({ kind: 'discard', then });
      return;
    }
    finish(then);
  }

  function finish(then: Then): void {
    discard();
    if (then === 'stop-editing') {
      editing = false;
      baseline = null;
      return;
    }
    // The move rides the draft entry's own pop, so the history stack is
    // settled before the page leaves it.
    leave =
      then === 'back'
        ? () => location.assign('/')
        : then === 'reload'
          ? () => location.reload()
          : () => goTo(then.route, { force: true });
    // **The effect drops the entry, outside this popstate dispatch.** The
    // entries are `$state`, so a save's answer landing under the open confirm
    // still re-runs it once the dialog entry goes; a nested `back()` here
    // would be issued from inside a traversal. With no entry to drop - a
    // clean page - the move runs now.
    if (!draftEntry) {
      const after = leave;
      leave = null;
      after?.();
    }
  }

  function toggleEditing(): void {
    if (saving) return;
    if (editing) begin('stop-editing');
    else {
      editing = true;
      baseline = frameFingerprint;
    }
  }

  function goHome(event: MouseEvent): void {
    if (dirty) {
      event.preventDefault();
      begin('back');
    }
  }

  /** What a removal would leave behind, in the words the confirm draws. */
  function depends(entry: { group: string; label: string; parent: string | null }): string {
    if (entry.group === 'project') {
      if (home.wire === null) {
        return 'its sessions cannot be read yet; the save checks them before writing';
      }
      const project = entry.label.split(' / ')[1] ?? '';
      const seats = home.wire.agents.filter(
        (agent) =>
          agent.slot.org === entry.parent &&
          agent.slot.project === project &&
          agent.lifecycle !== 'Sleeping',
      );
      if (seats.length === 0) return 'no live sessions; the save removes it at once';
      return `${seats.length} live session${seats.length === 1 ? '' : 's'} (${seats
        .map((agent) => agent.slot.label)
        .join(', ')}); the save will refuse until they close`;
    }
    if (entry.group === 'account') {
      const row = home.wire?.accounts.loading.find((held) => held.display_name === entry.label);
      if (row?.state === 'loading') {
        return 'its usage probe is still running; the save will refuse until it settles';
      }
      return 'sessions already bound to it keep running on its credential until they end';
    }
    if (entry.group === 'slack') {
      return 'its pump keeps sweeping on the old token until a server restart';
    }
    return 'its parameters stop applying at the next spawn';
  }

  function addNew(area: string, group: string, parent: string | null): void {
    const held = frame;
    if (held.status !== 'ready') return;
    const added = addEntry(held.document, draft, area, group, parent);
    if (added !== null) focusAdd = added.path;
  }
</script>

<main class="wrap settings-page">
  {#if frame.status === 'waiting'}
    <p class="settings-pending">Reading the effective config...</p>
  {:else if frame.status === 'failed'}
    <p class="settings-pending">{frame.detail}</p>
  {:else}
    <SettingsBody
      document={frame.document}
      {mark}
      {cliVersion}
      {selected}
      onSelect={(id: string) => {
        selected = id;
      }}
      {editing}
      {draft}
      {saving}
      {focusAdd}
      onToggleEditing={toggleEditing}
      onValue={(key: SettingsKey, value: unknown) => setValue(draft, key, value)}
      onEntryValue={(path: string, field: string, value: unknown) =>
        setEntryValue(draft, path, field, value)}
      onAdd={addNew}
      onRemoveRequest={(entry: EntryTarget) => {
        openPending({ kind: 'remove', entry });
      }}
      onCancelAdd={(path: string) => {
        delete draft.adds[path];
        // A later add of the same entry must take the keyboard again.
        if (focusAdd === path) focusAdd = null;
      }}
      onUndoRemove={(path: string) => undoRemove(draft, path)}
      errorPath={refusal?.keyPath ?? null}
      onBack={goHome}
      {speaking}
      savedEnabled={savedSpeakingEnabled}
      speakingInstall={models.install}
      speakingActivate={models.activate}
      speakingBusy={models.busy}
      {speakingVoice}
      speakingRefusal={speakingPreview?.phase === 'failed'
        ? null
        : (speakingRefusal ?? speaking?.preview_error ?? null)}
      {speakingPreview}
      speakingPreviewFailure={previewFailure}
      speakingListening={seatVoice?.on ?? false}
      onSpeakingStopPreview={stopPreview}
      previewSeat={seat}
      onSpeakingInstall={(variant: string) => speakingAct({ dictate_install: { variant } })}
      onSpeakingActivate={(file: string) =>
        speakingAct({ dictate_activate: { role: 'speaking', file } })}
      onSpeakingDeactivate={() => speakingAct({ dictate_deactivate: { role: 'speaking' } })}
      onSpeakingVoice={chooseVoice}
      onSpeakingPreview={startPreview}
      biometric={home.wire === null ? null : home.wire.biometric}
      onRevokeBiometric={(enrolment: string, purpose: string) => {
        void connection.dispatch({ biometric_revoke: { enrolment, purpose } });
        // **This device's own item goes with its server row**: a revoked
        // registration must not leave a gesture that can never succeed, or
        // material a later rotation would rewrite the deleted row with.
        if (purpose === VAULT_PURPOSE && enrolment === enrolmentIdIfMinted()) {
          forgetVaultMaterial();
          // **A kept rotation goes with it.** This device no longer holds the
          // enrolment the token would be sealed into; leaving it in memory
          // would outlive the row it belongs to.
          forgetVaultRotation();
          void remove(VAULT_PURPOSE)
            .catch(() => {})
            .then(() => {
              refreshDevice();
            });
        }
      }}
      {device}
      onVaultAction={vaultAction}
      vault={home.wire === null ? undefined : home.wire.vault}
      onLockVault={() => {
        void connection.dispatch('vault_lock');
      }}
    />

    {#if editing && (dirty > 0 || saving || refusal !== null || saved || conflict !== null || restart.length > 0)}
      <div class="settings-dock">
        {#if restart.length > 0}
          <div class="settings-restart" role="status">
            <span class="t">saved. these need a server restart:</span>
            <span class="keys">{restart.join(' · ')}</span>
            <button type="button" class="settings-link" onclick={() => (restart = [])}>
              dismiss
            </button>
          </div>
        {/if}
        <div class="settings-savebar" role="region" aria-label="unsaved changes">
          <span class="count">{dirty} unsaved</span>
          {#if claim.kind === 'refusal'}
            <span class="said bad" role="alert">{claim.message}</span>
            {#if claim.reason === 'stale' || conflict !== null}
              <button type="button" class="settings-btn" onclick={() => begin('reload')}>
                reload
              </button>
            {/if}
          {:else if claim.kind === 'conflict'}
            <span class="said bad" role="alert"
              >forge.toml changed since this page loaded it; reload to edit it</span
            >
            <button type="button" class="settings-btn" onclick={() => begin('reload')}>
              reload
            </button>
          {:else if claim.kind === 'saving'}
            <span class="said">saving...</span>
          {:else if claim.kind === 'saved'}
            <span class="saved">saved</span>
          {/if}
          <span class="spacer"></span>
          <button type="button" class="settings-btn ghost" disabled={saving} onclick={discard}>
            discard
          </button>
          <button
            type="button"
            class="settings-btn go"
            disabled={saving || dirty === 0 || conflict !== null}
            onclick={save}
          >
            save
          </button>
        </div>
      </div>
    {/if}

    {#if pending?.kind === 'remove'}
      <ConfirmDialog
        title={`Remove ${pending.entry.label}?`}
        body={depends(pending.entry)}
        confirm="remove"
        fallback="settings-area-title"
        onconfirm={() => settlePending('confirm')}
        oncancel={() => settlePending('cancel')}
      />
    {:else if pending?.kind === 'discard'}
      <ConfirmDialog
        title="Discard these changes?"
        body="The edits, added entries and removals on this page will be lost."
        confirm="discard"
        fallback="settings-area-title"
        onconfirm={() => settlePending('confirm')}
        oncancel={() => settlePending('cancel')}
      />
    {/if}

    {#if dialog !== null}
      <VaultUnlockDialog
        variant={dialog}
        busy={dialogBusy}
        reason={dialogReason}
        biometric={biometricOf(device)}
        gesture={gestureOf(device)}
        startgesture={dialogGesture}
        ongesture={gestureUnlock}
        onpassword={submitVaultPassword}
        oncancel={closeDialog}
        fallback="vault-lock"
      />
    {/if}
  {/if}
</main>
