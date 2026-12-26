<script lang="ts">
  import { onMount, tick } from 'svelte';

  import { reasonOf } from '../biometric';
  import { readDeviceGate, type DeviceGate } from '../biometric/device';
  import {
    enrolVault,
    enrolmentIdIfMinted,
    forgetVaultDevice,
    forgetVaultMaterial,
    forgetVaultRotation,
    releaseVaultMaterial,
    unlockVault,
  } from '../biometric/vault-enrolment';
  import { VAULT_PURPOSE } from '../biometric/vault';
  import Brand from '../components/Brand.svelte';
  import { platform } from '../platform';
  import { report } from '../report';
  import { hrefFor } from '../routes';
  import type { Connection } from '../socket';
  import type { HomeWire } from '../wire/home';
  import {
    clientRows,
    deviceRow,
    gestureLabel,
    sessionRow,
    unlockBody,
    type DeviceAction,
  } from './view';

  /**
   * The vault page: the shared session, this client's own enrolment and
   * every client the core holds.
   *
   * The session, the clients list and this client's row all cross on the
   * home wire the route hands over; the gate read is local and starts
   * `reading`. The inline enrol and unlock forms open inside the this-client
   * row card, so a press never leaves the page, and every action's outcome is
   * drawn: the gate read, the form's refusal, the row's own state.
   */
  let {
    connection,
    wire,
    mark = null,
  }: {
    connection: Connection;
    wire: HomeWire | null;
    mark?: string | null;
  } = $props();

  /** The clock the clients list's ages read against; ticking keeps a sitting page honest. */
  let nowSeconds = $state(Math.floor(Date.now() / 1000));

  /** This client's gate state; `reading` until the local read lands. */
  let device = $state<DeviceGate>({ outcome: 'reading' });
  /** This client's minted enrolment id, read from storage when it moves. */
  let myId = $state<string | null>(enrolmentIdIfMinted());
  /** The inline form open in the this-client row card. */
  let form = $state<null | 'enrol' | 'unlock'>(null);
  /**
   * The request currently in flight, if any. Each request owns its busy token
   * from the press to its own end, so a stale completion cannot clear a newer
   * request's busy and the form lifecycle never clears one still running.
   */
  let busy = $state<InFlight | null>(null);
  /**
   * The form's run: every open and close advances it, so a request started
   * under an older run is abandoned and its completion writes nothing.
   */
  let formRun = $state(0);
  let nextToken = 0;
  /** The in-flight action for the current form run, or null once abandoned. */
  const working = $derived(busy !== null && busy.run === formRun ? busy.kind : null);
  /** The refusal under the active form, in the bad tone. */
  let refusal = $state<string | null>(null);
  /**
   * The revoke press waiting on its wire answer, if any. A revoke command is
   * fire-and-forget, so this holds from the press until the list folds the
   * row away, a refusal lands, or the bounded fallback gives up.
   */
  let pendingRevoke = $state<PendingRevoke | null>(null);
  /**
   * The own-device cleanup still owed after the revoke's answer timer gave up.
   * Kept separate from `pendingRevoke` so a late wire fold still runs it.
   */
  let owedOwnCleanup = $state<PendingRevoke | null>(null);
  /** The bounded wait for a revoke's answer, cleared when it settles. */
  let revokeTimer: ReturnType<typeof setTimeout> | null = null;
  /** The refusal a failed lock press draws under the session row. */
  let lockRefusal = $state<string | null>(null);
  /** The refusal a failed revoke press draws under the clients card. */
  let revokeRefusal = $state<string | null>(null);
  /** Whether the unlock form's password fields were revealed by the link. */
  let passwordRevealed = $state(false);
  let password = $state('');
  let code = $state('');
  /** The control that opened the active form, to return the keyboard to. */
  let trigger: HTMLElement | null = null;
  let passwordEl: HTMLInputElement | undefined = $state();
  let gestureEl: HTMLButtonElement | undefined = $state();
  /** Stable controls to fall back to when the trigger left with its row. */
  let lockEl: HTMLButtonElement | undefined = $state();
  let homeEl: HTMLAnchorElement | undefined = $state();
  /** The clients heading, to take the keyboard when a revoking row leaves. */
  let clientsHeadingEl: HTMLHeadingElement | undefined = $state();

  interface InFlight {
    kind: 'enrol' | 'gesture' | 'unlock';
    /** The form run the request started under. */
    run: number;
    /** Unique per request, so only its own end clears the busy it took. */
    token: number;
  }

  interface PendingRevoke {
    enrolment: string;
    purpose: string;
    /** Whether the row is this client's own vault enrolment. */
    mine: boolean;
  }

  /** How long a revoke press waits for its wire end before it gives up. */
  const REVOKE_ANSWER_MS = 15_000;

  const vault = $derived(wire?.vault ?? null);
  const list = $derived(wire?.biometric ?? null);
  const sessionState = $derived(vault === null ? null : sessionRow(vault));
  const count = $derived(list === null || list.outcome !== 'read' ? null : list.value.length);
  const listFailure = $derived(list === null || list.outcome !== 'failed' ? null : list.value);
  const rows = $derived(
    list === null || list.outcome !== 'read' ? [] : clientRows(list.value, myId, nowSeconds),
  );
  const myRow = $derived(
    list === null || list.outcome !== 'read' || myId === null
      ? null
      : (list.value.find((row) => row.id === myId) ?? null),
  );
  const deviceName = $derived(
    myRow?.device ?? (myId === null ? null : platform().biometricDeviceName(myId)),
  );
  const clientState = $derived.by(() => {
    if (vault === null || list === null) return null;
    return deviceRow({
      gate: device,
      locked: vault.locked,
      biometric: list,
      myId,
      deviceName,
    });
  });
  const gestureAvailable = $derived(device.outcome !== 'unavailable');
  const biometricGesture = $derived(biometricOf(device));
  const gestureWord = $derived(gestureLabel(biometricGesture));
  const unlockFormBody = $derived(unlockBody(gestureAvailable));
  const showPasswordFields = $derived(!gestureAvailable || passwordRevealed);

  /** Whether the gate's gesture is biometric, from a state that knows. */
  function biometricOf(gate: DeviceGate): boolean {
    return gate.outcome === 'ready' || gate.outcome === 'enrolled' ? gate.biometric : true;
  }

  /** Read this client's gate state again and keep the minted id in step. */
  async function refreshDevice(): Promise<void> {
    try {
      const next = await readDeviceGate();
      device = next;
    } catch (why) {
      device = { outcome: 'unavailable', reason: reasonOf(why) };
    }
    myId = enrolmentIdIfMinted();
  }

  onMount(() => {
    void refreshDevice();
    const clock = setInterval(() => {
      nowSeconds = Math.floor(Date.now() / 1000);
    }, 30_000);
    const stopMessages = connection.onMessage((message) => {
      if (message.kind !== 'error' || message.what !== 'dispatch') return;
      if (message.seat !== null && message.seat !== undefined) return;
      // A prompt refusal names the dispatch it answered; it is not this revoke's.
      if (typeof message.dispatch_id === 'number') return;
      if (pendingRevoke === null && owedOwnCleanup === null) return;
      if (pendingRevoke !== null) {
        const settled = pendingRevoke;
        clearPendingRevoke();
        revokeRefusal = message.why;
        // The refusal answers this record only; an unrelated owed cleanup
        // stands for its own wire fold.
        if (owedFor(settled)) owedOwnCleanup = null;
        clearRevokePress(settled);
        return;
      }
      owedOwnCleanup = null;
      revokeRefusal = message.why;
      clearRevokePress();
    });
    return () => {
      clearInterval(clock);
      stopMessages();
      clearRevokeTimer();
    };
  });

  /** Stop the bounded revoke wait, if one runs. */
  function clearRevokeTimer(): void {
    if (revokeTimer === null) return;
    clearTimeout(revokeTimer);
    revokeTimer = null;
  }

  /** Clear the pending revoke and its fallback wait. */
  function clearPendingRevoke(): void {
    pendingRevoke = null;
    clearRevokeTimer();
  }

  /** Whether two revoke records name the same enrolment purpose. */
  function sameRevoke(
    a: { enrolment: string; purpose: string },
    b: { enrolment: string; purpose: string },
  ): boolean {
    return a.enrolment === b.enrolment && a.purpose === b.purpose;
  }

  /** Whether the pending revoke still names the same row. */
  function samePending(pending: PendingRevoke): boolean {
    return pendingRevoke !== null && sameRevoke(pendingRevoke, pending);
  }

  /** Whether the owed own-device cleanup is still for this revoke. */
  function owedFor(pending: PendingRevoke): boolean {
    return owedOwnCleanup !== null && sameRevoke(owedOwnCleanup, pending);
  }

  /** Whether the read list no longer carries the given enrolment purpose. */
  function revokedOnWire(revoke: { enrolment: string; purpose: string }): boolean {
    if (list === null || list.outcome !== 'read') return false;
    return !list.value.some(
      (entry) =>
        entry.id === revoke.enrolment &&
        entry.purposes.some((purpose) => purpose.purpose === revoke.purpose),
    );
  }

  /**
   * The revoke control the user pressed, kept while its row or card can still
   * leave the DOM so the removal can note whether the keyboard sat on it.
   */
  let revokePress: { enrolment: string; purpose: string; control: HTMLElement | null } | null =
    null;

  /** Whether the pressed revoke control held the keyboard as its row/card left. */
  let revokeFocusLeaves = false;

  /** Forget the tracked revoke press; `match` narrows it to one enrolment purpose. */
  function clearRevokePress(match?: { enrolment: string; purpose: string }): void {
    if (match !== undefined && (revokePress === null || !sameRevoke(revokePress, match))) return;
    revokePress = null;
  }

  /** Hand the keyboard to the clients heading when the revoking row leaves. */
  function focusAfterRowRemoval(): void {
    if (clientsHeadingEl?.isConnected === true) {
      clientsHeadingEl.focus();
      return;
    }
    if (homeEl?.isConnected === true) homeEl.focus();
  }

  /** Drop this client's own vault record: held material, rotation, gate and minted id. */
  async function cleanupOwnDevice(): Promise<void> {
    forgetVaultMaterial();
    forgetVaultRotation();
    await forgetVaultDevice();
    myId = enrolmentIdIfMinted();
    await refreshDevice();
  }

  /** The wire folded the pending row away: clear it and drop this client's own record. */
  async function completeRevoke(pending: PendingRevoke): Promise<void> {
    if (!samePending(pending)) return;
    const handoff = revokeFocusLeaves;
    revokeFocusLeaves = false;
    clearPendingRevoke();
    if (owedFor(pending)) owedOwnCleanup = null;
    clearRevokePress(pending);
    if (handoff) focusAfterRowRemoval();
    if (!pending.mine) return;
    await cleanupOwnDevice();
  }

  /** Run the own-device cleanup the answer timer left owed once the late fold lands. */
  async function completeOwedCleanup(owed: PendingRevoke): Promise<void> {
    if (owedOwnCleanup === null || !sameRevoke(owedOwnCleanup, owed)) return;
    const handoff = revokeFocusLeaves;
    revokeFocusLeaves = false;
    owedOwnCleanup = null;
    clearRevokePress(owed);
    if (handoff) focusAfterRowRemoval();
    await cleanupOwnDevice();
  }

  // Before the row or the clients card leaves the DOM, note whether the
  // keyboard sat on the pressed revoke control, so the removal hands focus
  // somewhere deliberate instead of dropping it on the body.
  $effect.pre(() => {
    const unread = list === null || list.outcome !== 'read';
    const press = revokePress;
    if (press === null || press.control === null) return;
    if (!unread && !revokedOnWire(press)) return;
    if (document.activeElement === press.control) revokeFocusLeaves = true;
  });

  $effect(() => {
    const pending = pendingRevoke;
    if (pending !== null && revokedOnWire(pending)) {
      void completeRevoke(pending);
      return;
    }
    const owed = owedOwnCleanup;
    if (owed !== null && revokedOnWire(owed)) {
      void completeOwedCleanup(owed);
      return;
    }
    const press = revokePress;
    if (press === null) return;
    const unread = list === null || list.outcome !== 'read';
    if (!revokeFocusLeaves || (!unread && !revokedOnWire(press))) return;
    revokeFocusLeaves = false;
    clearRevokePress();
    focusAfterRowRemoval();
  });

  /** A stable signature of the wire's biometric list, to notice when it moves. */
  function listSignature(biometric: HomeWire['biometric'] | null): string {
    if (biometric === null) return 'none';
    if (biometric.outcome !== 'read') return `failed:${biometric.value}`;
    return JSON.stringify(
      biometric.value.map((entry) => [
        entry.id,
        entry.device,
        entry.purposes.map((purpose) => [
          purpose.purpose,
          purpose.last_used_at?.secs_since_epoch ?? null,
        ]),
      ]),
    );
  }

  // A refusal describes the wire it was refused against; once that state moves
  // it is stale, so the lines clear with the lock state and the clients list.
  let seenLocked: boolean | undefined;
  let lockSeen = false;
  $effect(() => {
    const locked = wire?.vault?.locked;
    if (!lockSeen) {
      lockSeen = true;
      seenLocked = locked;
      return;
    }
    if (locked === seenLocked) return;
    seenLocked = locked;
    lockRefusal = null;
  });

  let seenList: string | null = null;
  let listSeen = false;
  $effect(() => {
    const signature = listSignature(wire?.biometric ?? null);
    if (!listSeen) {
      listSeen = true;
      seenList = signature;
      return;
    }
    if (signature === seenList) return;
    seenList = signature;
    revokeRefusal = null;
  });

  /** Put the keyboard where the opened form begins. */
  async function focusForm(kind: 'enrol' | 'unlock'): Promise<void> {
    await tick();
    if (form !== kind) return;
    if (kind === 'unlock' && gestureAvailable) {
      gestureEl?.focus();
      return;
    }
    passwordEl?.focus();
  }

  async function focusPassword(): Promise<void> {
    await tick();
    if (form !== 'unlock' || !passwordRevealed) return;
    passwordEl?.focus();
  }

  /** Take busy for a request, or null when one already runs for this form. */
  function begin(kind: InFlight['kind']): InFlight | null {
    if (working !== null) return null;
    nextToken += 1;
    const request: InFlight = { kind, run: formRun, token: nextToken };
    busy = request;
    return request;
  }

  /** Whether a request still belongs to the form run it started under. */
  function current(request: InFlight): boolean {
    return request.run === formRun;
  }

  /** Release the busy this request owns, leaving a newer request's busy alone. */
  function end(request: InFlight): void {
    if (busy?.token === request.token) busy = null;
  }

  function openForm(kind: 'enrol' | 'unlock', from: HTMLElement | null): void {
    formRun += 1;
    refusal = null;
    password = '';
    code = '';
    passwordRevealed = false;
    trigger = from;
    form = kind;
    void focusForm(kind);
  }

  function closeForm(): void {
    const wasOpen = form !== null;
    const back = trigger;
    trigger = null;
    formRun += 1;
    form = null;
    refusal = null;
    password = '';
    code = '';
    passwordRevealed = false;
    if (!wasOpen) return;
    if (back?.isConnected === true) {
      back.focus();
      return;
    }
    // The trigger may have gone with the row it sat in (an unlock or enrol
    // success removes the row action); focus a control that outlives it.
    const fallback = lockEl?.isConnected === true ? lockEl : homeEl;
    fallback?.focus();
  }

  function cancelForm(): void {
    closeForm();
  }

  function revealPasswordFields(): void {
    passwordRevealed = true;
    void focusPassword();
  }

  /** The this-client row's one action: open its form, or enrol at once when open. */
  function deviceAction(action: DeviceAction | null, event: MouseEvent): void {
    if (action === null) return;
    if (working !== null || pendingRevoke !== null) return;
    const from = event.currentTarget instanceof HTMLElement ? event.currentTarget : null;
    if (action.kind === 'unlock') {
      openForm('unlock', from);
      return;
    }
    if (wire?.vault?.locked === false) {
      trigger = from;
      void enrolDevice(from);
      return;
    }
    openForm('enrol', from);
  }

  /** Enrol this client against the material the open session hands out. */
  async function enrolDevice(
    from: HTMLElement | null,
    held?: InFlight,
    unlockedHere = false,
  ): Promise<void> {
    if (device.outcome === 'enrolling') return;
    const request = held ?? begin('enrol');
    if (request === null) return;
    const run = request.run;
    const previous = device;
    device = { outcome: 'enrolling' };
    try {
      const result = await enrolVault(connection);
      if (result.outcome === 'enrolled') {
        myId = enrolmentIdIfMinted();
        device = { outcome: 'enrolled', biometric: biometricOf(previous) };
        if (run === formRun) closeForm();
        void refreshDevice();
        return;
      }
      if (result.outcome === 'no_material') {
        if (unlockedHere) {
          if (wire?.vault?.locked === true) {
            device = previous;
            if (run === formRun) {
              if (form !== 'enrol') openForm('enrol', from);
              refusal = 'the vault locked again; unlock it to enrol';
            }
            return;
          }
          device = {
            outcome: 'failed',
            reason: 'the unlocked vault session holds no refresh token to enrol this client with',
          };
          if (run === formRun) closeForm();
          return;
        }
        device = previous;
        if (run === formRun) {
          if (form !== 'enrol') openForm('enrol', from);
          refusal =
            wire?.vault?.locked === false
              ? 'this connection has not unlocked the vault: enter the master password to enrol this client'
              : 'the vault locked again; unlock it to enrol';
        }
        return;
      }
      if (result.outcome === 'unchanged') {
        device =
          previous.outcome === 'enrolled'
            ? { ...previous, note: result.reason }
            : { outcome: 'failed', reason: result.reason };
        if (run === formRun) closeForm();
        return;
      }
      device =
        result.outcome === 'unavailable'
          ? { outcome: 'unavailable', reason: result.reason }
          : { outcome: 'failed', reason: result.reason };
      if (run === formRun) closeForm();
    } finally {
      end(request);
    }
  }

  /** The unlock form's gesture press: release the material, then unlock. */
  async function unlockWithGesture(): Promise<void> {
    const request = begin('gesture');
    if (request === null) return;
    refusal = null;
    try {
      const released = await releaseVaultMaterial(connection);
      if (!current(request)) return;
      if (released.outcome === 'released') {
        const answer = await unlockVault(connection, { released: released.material });
        if (!current(request)) return;
        if (answer.outcome === 'unlocked') {
          closeForm();
          return;
        }
        refusal = answer.reason;
        return;
      }
      if (released.outcome === 'not_enrolled') {
        refusal = 'this device has nothing enrolled; use the password';
        await refreshDevice();
        return;
      }
      refusal = released.reason;
    } catch (why) {
      if (current(request)) refusal = reasonOf(why);
    } finally {
      end(request);
    }
  }

  /** The enrol form: unlock the vault with the password, then enrol. */
  async function submitEnrol(): Promise<void> {
    const request = begin('enrol');
    if (request === null) return;
    refusal = null;
    try {
      const answer = await unlockVault(connection, { password, two_factor: code });
      if (!current(request)) return;
      if (answer.outcome === 'refused') {
        refusal = answer.reason;
        return;
      }
      await enrolDevice(trigger, request, true);
    } catch (why) {
      if (current(request)) refusal = reasonOf(why);
    } finally {
      end(request);
    }
  }

  /** The unlock form's password path. */
  async function submitUnlock(): Promise<void> {
    const request = begin('unlock');
    if (request === null) return;
    refusal = null;
    try {
      const answer = await unlockVault(connection, { password, two_factor: code });
      if (!current(request)) return;
      if (answer.outcome === 'refused') {
        refusal = answer.reason;
        return;
      }
      closeForm();
    } catch (why) {
      if (current(request)) refusal = reasonOf(why);
    } finally {
      end(request);
    }
  }

  function submitEnrolForm(event: SubmitEvent): void {
    event.preventDefault();
    void submitEnrol();
  }

  function submitUnlockForm(event: SubmitEvent): void {
    event.preventDefault();
    void submitUnlock();
  }

  /** Lock the shared vault; a closed socket reports instead of throwing. */
  async function lock(): Promise<void> {
    lockRefusal = null;
    try {
      await connection.dispatch('vault_lock');
    } catch (why) {
      report('the vault lock was not sent', why);
      lockRefusal = reasonOf(why);
    }
  }

  /**
   * Revoke one purpose's blob: the press holds until the list folds the row
   * away, a seatless dispatch refusal lands, or the fallback gives up. A
   * dispatch that throws did not cross, so it only refuses and keeps this
   * client's own id and gate record for a retry.
   */
  async function revoke(
    enrolment: string,
    purpose: string,
    control: EventTarget | null,
  ): Promise<void> {
    if (working !== null || pendingRevoke !== null) return;
    const mine = purpose === VAULT_PURPOSE && enrolment === enrolmentIdIfMinted();
    const pending: PendingRevoke = { enrolment, purpose, mine };
    revokePress = {
      enrolment,
      purpose,
      control: control instanceof HTMLElement ? control : null,
    };
    pendingRevoke = pending;
    if (mine) owedOwnCleanup = pending;
    revokeRefusal = null;
    revokeTimer = setTimeout(() => {
      revokeTimer = null;
      if (pendingRevoke === null) return;
      clearPendingRevoke();
      revokeRefusal = 'the revoke did not answer';
    }, REVOKE_ANSWER_MS);
    try {
      await connection.dispatch({ biometric_revoke: { enrolment, purpose } });
    } catch (why) {
      report('the revoke was not sent', why);
      if (owedFor(pending)) owedOwnCleanup = null;
      if (!samePending(pending)) {
        clearRevokePress(pending);
        return;
      }
      clearPendingRevoke();
      revokeRefusal = reasonOf(why);
      clearRevokePress(pending);
    }
  }
</script>

{#if wire === null}
  <main class="wrap vault-page">
    <p class="pending">Reading the vault...</p>
  </main>
{:else}
  <main class="wrap vault-page">
    <header class="top pagetop">
      <div class="brand">
        <Brand name={mark} />
        <span class="word">forge</span>
      </div>
      <div class="title">
        <h1 class="t">vault</h1>
        <span class="s">the shared session and the clients enrolled against it</span>
        <span class="s short">this client &middot; clients</span>
      </div>
      <a class="back" href={hrefFor({ name: 'home' })} bind:this={homeEl}>&larr; home</a>
    </header>

    {#if vault === null}
      <p class="pending">No [vault] is configured, so there is no session to enrol against.</p>
    {:else if sessionState !== null && clientState !== null}
      <section class="block">
        <h2 class="hd4">vault <span class="why">the shared session and this client</span></h2>
        <div class="rowcard">
          <span class="role">session</span>
          <div class="rfacts">
            <div class="rnm"><span class="dot {sessionState.dot}"></span>{sessionState.word}</div>
            <div class="rmeta">{sessionState.idle}</div>
            {#if sessionState.detail !== null}
              <div class="rmeta">{sessionState.detail}</div>
            {/if}
          </div>
          {#if sessionState.canLock}
            <div class="rside">
              <button type="button" class="btn" bind:this={lockEl} onclick={() => void lock()}
                >lock</button
              >
            </div>
          {/if}
        </div>
        {#if lockRefusal !== null}
          <p class="refusal" role="alert">{lockRefusal}</p>
        {/if}
        <div class="rowcard">
          <span class="role">this client</span>
          <div class="rfacts">
            <div class="rnm"><span class="dot {clientState.dot}"></span>{clientState.word}</div>
            {#each clientState.lines as line, i (`${i}/${line.text}`)}
              <div class="rmeta" class:bad={line.bad === true}>{line.text}</div>
            {/each}
            {#if clientState.note !== null}
              <p class="note" role="status">{clientState.note}</p>
            {/if}
          </div>
          {#if clientState.action !== null}
            <div class="rside">
              <button
                type="button"
                class="btn go"
                disabled={clientState.action.disabled || working !== null}
                aria-disabled={clientState.action.disabled ||
                  working !== null ||
                  pendingRevoke !== null ||
                  undefined}
                onclick={(event) => deviceAction(clientState.action, event)}
              >
                {clientState.action.label}
              </button>
            </div>
          {/if}
          {#if form === 'enrol'}
            <form class="vform" onsubmit={submitEnrolForm}>
              <div class="ft">unlock to enrol this client</div>
              <div class="fb">
                Enrolling binds a key to this device, and the vault must be open to read its
                material. Enter the Vaultwarden master password; add the 2FA code when your account
                asks for one.
              </div>
              <div class="fields">
                <div class="field main">
                  <label for="vault-enrol-password">master password</label>
                  <input
                    class="fld"
                    data-editor="nowhere"
                    id="vault-enrol-password"
                    type="password"
                    autocomplete="current-password"
                    placeholder="master password"
                    bind:value={password}
                    bind:this={passwordEl}
                  />
                </div>
                <div class="field code">
                  <label for="vault-enrol-code">2FA code (optional)</label>
                  <input
                    class="fld"
                    data-editor="nowhere"
                    id="vault-enrol-code"
                    type="text"
                    autocomplete="one-time-code"
                    inputmode="numeric"
                    placeholder="6 digits"
                    bind:value={code}
                  />
                </div>
              </div>
              <div class="acts">
                <button type="submit" class="btn go" disabled={working !== null}>
                  {working === 'enrol' ? 'unlocking...' : 'Unlock and enrol'}
                </button>
                <button
                  type="button"
                  class="btn link"
                  disabled={working !== null}
                  onclick={cancelForm}>cancel</button
                >
              </div>
              {#if refusal !== null}
                <p class="refusal" role="alert">{refusal}</p>
              {/if}
            </form>
          {/if}
          {#if form === 'unlock'}
            <form class="vform" onsubmit={submitUnlockForm}>
              <div class="ft">unlock the vault</div>
              <div class="fb">{unlockFormBody}</div>
              {#if gestureAvailable}
                <button
                  type="button"
                  class="gesture"
                  bind:this={gestureEl}
                  disabled={working !== null}
                  onclick={() => void unlockWithGesture()}
                >
                  {working === 'gesture'
                    ? `waiting for ${biometricGesture ? 'this device' : 'the device password'}...`
                    : gestureWord}
                </button>
              {/if}
              {#if showPasswordFields}
                <div class="fields">
                  <div class="field main">
                    <label for="vault-unlock-password">master password</label>
                    <input
                      class="fld"
                      data-editor="nowhere"
                      id="vault-unlock-password"
                      type="password"
                      autocomplete="current-password"
                      placeholder="master password"
                      bind:value={password}
                      bind:this={passwordEl}
                    />
                  </div>
                  <div class="field code">
                    <label for="vault-unlock-code">2FA code (optional)</label>
                    <input
                      class="fld"
                      data-editor="nowhere"
                      id="vault-unlock-code"
                      type="text"
                      autocomplete="one-time-code"
                      inputmode="numeric"
                      placeholder="6 digits"
                      bind:value={code}
                    />
                  </div>
                </div>
                <div class="acts">
                  <button type="submit" class="btn go" disabled={working !== null}>
                    {working === 'unlock' ? 'unlocking...' : 'Unlock'}
                  </button>
                  <button
                    type="button"
                    class="btn link"
                    disabled={working !== null}
                    onclick={cancelForm}>cancel</button
                  >
                </div>
              {:else}
                <div class="acts">
                  <button type="button" class="btn link" onclick={revealPasswordFields}>
                    use the Vaultwarden password
                  </button>
                  <button
                    type="button"
                    class="btn link"
                    disabled={working !== null}
                    onclick={cancelForm}>cancel</button
                  >
                </div>
              {/if}
              {#if refusal !== null}
                <p class="refusal" role="alert">{refusal}</p>
              {/if}
            </form>
          {/if}
        </div>
      </section>

      <section class="block">
        <h2 class="hd4" tabindex="-1" bind:this={clientsHeadingEl}>
          clients
          {#if count !== null}<span class="ct">{count}</span>{/if}
          <span class="why">every device the core holds; revoke drops one purpose's blob</span>
        </h2>
        {#if listFailure !== null}
          <p class="refusal">The enrolment list could not be read: {listFailure}</p>
        {:else if rows.length === 0}
          <div class="empty">
            <span class="emark" aria-hidden="true">
              <svg
                viewBox="0 0 24 24"
                fill="none"
                stroke="currentColor"
                stroke-width="1.6"
                stroke-linecap="round"
                stroke-linejoin="round"
              >
                <rect x="4" y="10.5" width="16" height="10" rx="2.5" />
                <path d="M8 10.5V7.5a4 4 0 0 1 8 0v3" />
                <circle cx="12" cy="15.5" r="1.3" fill="currentColor" stroke="none" />
              </svg>
            </span>
            <div class="t">No client has enrolled</div>
            <div class="d">
              Enrol this client while the vault is unlocked; later starts can unlock the vault with
              this device's gesture instead of the password.
            </div>
          </div>
        {:else}
          <div class="clients-card">
            {#each rows as entry (entry.id)}
              <div class="client">
                <div class="chead">
                  <div class="nm">
                    {entry.device}
                    {#if entry.mine}<span class="mine">this client</span>{/if}
                  </div>
                  <div class="when">{entry.enrolled}</div>
                </div>
                <div class="plist">
                  {#each entry.purposes as purpose (purpose.purpose)}
                    {@const revoking =
                      pendingRevoke?.enrolment === entry.id &&
                      pendingRevoke.purpose === purpose.purpose}
                    <div class="prow">
                      <span class="pcode">{purpose.purpose}</span>
                      <span class="use">{purpose.use}</span>
                      <button
                        type="button"
                        class="rev"
                        disabled={working !== null}
                        aria-disabled={working !== null || pendingRevoke !== null || undefined}
                        aria-busy={revoking ? 'true' : undefined}
                        aria-label={revoking
                          ? `revoking ${purpose.purpose} on ${entry.device}`
                          : purpose.ariaLabel}
                        onclick={(event) =>
                          void revoke(entry.id, purpose.purpose, event.currentTarget)}
                        >{revoking ? 'revoking...' : 'revoke'}</button
                      >
                    </div>
                  {/each}
                </div>
              </div>
            {/each}
          </div>
          <p class="note">
            A revoked device falls back to the Vaultwarden password on its next start until someone
            enrols it again. The list is the core's runtime state, not a <code>forge.toml</code> key.
          </p>
        {/if}
        {#if pendingRevoke !== null && (listFailure !== null || rows.length === 0)}
          <p class="pending pending-status" role="status">revoking {pendingRevoke.purpose}...</p>
        {/if}
        {#if revokeRefusal !== null}
          <p class="refusal" role="alert">{revokeRefusal}</p>
        {/if}
      </section>
    {/if}
  </main>
{/if}

<style>
  .vault-page .btn[aria-disabled='true'],
  .vault-page .rev[aria-disabled='true'] {
    opacity: 0.5;
    cursor: default;
  }
  .vault-page .btn[aria-disabled='true']:hover {
    border-color: var(--line);
    color: var(--muted);
  }
  .vault-page .btn.go[aria-disabled='true']:hover {
    color: var(--accent);
  }
  .vault-page .rev[aria-disabled='true']:hover {
    color: var(--dim);
    border-color: var(--line);
  }
  .vault-page .pending.pending-status {
    margin-top: 10px;
    text-align: left;
  }
</style>
