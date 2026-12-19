<script lang="ts">
  /**
   * The share sheet: the files another app shared with forge, a seat to send
   * them to, and the words that go with them.
   *
   * **Words alone are a share, and they send as an ordinary prompt**: the
   * sheet carries the text the intent shared in its box, and sends it with no
   * upload. With files, the upload comes first and the prompt second - the
   * agent is messaged only after the server has answered the paths it wrote,
   * so a failed upload sends nothing; a retry continues from the server's
   * offsets while it still holds the upload and starts over when it does not,
   * and the sheet says which.
   *
   * The box carries the composer's own dictation: one take, one landing, the
   * same `DictateControl` every box in this client wears.
   */
  import { untrack } from 'svelte';

  import Picker from '../components/Picker.svelte';
  import type { PickOption } from '../components/picker';
  import {
    Dictation,
    abandonOnDestroy,
    openCapture,
    takeCounts,
    takePhase,
    takeSilenceLine,
  } from '../composer/dictate.svelte';
  import { axesFor, deviceFor, rememberAxes, rememberDevice } from '../composer/dictation';
  import DictateControl from '../composer/DictateControl.svelte';
  import DictationPanel from '../composer/DictationPanel.svelte';
  import Field from '../composer/Field.svelte';
  import { Landing } from '../composer/landing';
  import TakeCard from '../composer/TakeCard.svelte';
  import { joined, noticeLine } from '../composer/view';
  import { composerFrom } from '../composer/wire';
  import { slotOf } from '../protocol';
  import { variantOf } from '../session/apply';
  import { watchSession, type SessionRead } from '../session/live';
  import { DEFAULT_AXES, type DictateAxes } from '../session/wire';
  import type { Connection } from '../socket';
  import { mintPromptId } from '../wire/ids';
  import type { SessionSlot } from '../wire/types';
  import {
    MAX_SHARE_BYTES,
    composePrompt,
    sizeLabel,
    uploadShare,
    type Shared,
    type UploadFn,
  } from './upload';

  let {
    connection,
    seats,
    shared,
    dictate: offered = false,
    preselect = null,
    onclose,
    upload = uploadShare,
  }: {
    /** The open connection: the prompt rides it, and the seat's record does. */
    connection: Connection;
    /** Every seat the roster carries, in the order the picker draws them. */
    seats: SessionSlot[];
    /** The files and words the share handed this app, why there are none, or that it carried none. */
    shared: Shared;
    /** Whether this install offers dictation at all. */
    dictate?: boolean;
    /** The seat the reader was last on, offered as the picker's first value. */
    preselect?: SessionSlot | null;
    onclose: () => void;
    /** The upload, as a test hands its own. */
    upload?: UploadFn;
  } = $props();

  /** A seat's own key, which is what the picker's value names. */
  function seatKey(slot: SessionSlot): string {
    return [slot.org, slot.project, slot.label].join('\u0000');
  }

  /** How a seat is named: its project, then a thread's own label. */
  function seatLabel(slot: SessionSlot | null): string {
    if (slot === null) return 'no seat';
    return slot.label === 'orchestrator' ? slot.project : `${slot.project} \u{b7} ${slot.label}`;
  }

  // **The last seat is the picker's first value**, which is the sheet's own
  // preselection; a roster with no last seat opens on the first one, so the
  // sheet is usable without a pick and the person can change it. Read once,
  // at mount, on purpose: after that the picker is the reader's.
  //
  // **A preselect that is GONE is not replaced by a stranger**: the sheet
  // was opened to carry this share to that session, and silently adopting
  // the roster's first seat would let a take - and a carried landing - bind
  // to a seat the person never picked (#3221 review). Nothing is picked
  // until they choose.
  let pickedKey = $state<string | null>(
    untrack(() => {
      if (preselect !== null) {
        return seats.some((slot) => seatKey(slot) === seatKey(preselect))
          ? seatKey(preselect)
          : null;
      }
      const firstSeat = seats.length === 0 ? undefined : seats[0];
      return firstSeat === undefined ? null : seatKey(firstSeat);
    }),
  );
  const picked = $derived(seats.find((slot) => seatKey(slot) === pickedKey) ?? null);
  const seatId = $derived(picked === null ? '' : seatKey(picked));

  /** Every seat the picker offers, named as the sheet names one. */
  const seatOptions = $derived<PickOption[]>(
    seats.map((slot) => ({
      value: seatKey(slot),
      label: seatLabel(slot),
      note: slot.label === 'orchestrator' ? 'orchestrator' : 'thread',
    })),
  );

  // **The words the share carried open in the box.** A words-only share is
  // the prompt itself; words beside files are the message that goes with them.
  // Read once, at mount, on purpose: the sheet is keyed on the share, so a
  // new share is a fresh sheet rather than a box rewritten under the reader.
  let text = $state(untrack(() => shared.text ?? ''));
  let phase = $state<'idle' | 'uploading' | 'failed' | 'done'>('idle');
  let failure = $state<string | null>(null);
  /** The upload the last attempt began, so a retry can resume it. */
  let uploadId = $state<number | null>(null);
  /** Whether this send had a previous upload to resume at all. */
  let attempted = $state(false);
  /** Whether the attempt continued a held upload or began a new one. */
  let resumed = $state<boolean | null>(null);
  /**
   * The bytes each file has crossed this attempt, seeded by the begin's held
   * offsets and moved by that file's own reports.
   *
   * **Per file, because the reports are** (`Progress.sent` counts within its
   * file): a share's percentage is the sum over these, so a second file
   * starts where the first finished instead of dropping to its own few bytes
   * over the whole share (#3193 design review).
   */
  let sentFiles = $state<number[]>([]);
  let progress = $state<{ file: number; sent: number; total: number } | null>(null);
  /** The paths the server wrote; a failure after this point retries only the prompt. */
  let paths = $state<string[]>([]);
  let sentTo = $state<SessionSlot | null>(null);
  let field = $state<HTMLElement | null>(null);

  const total = $derived(shared.files.reduce((sum, file) => sum + file.size, 0));
  const over = $derived(total > MAX_SHARE_BYTES);

  /** How much of the share has crossed, as the bar draws it. */
  const percent = $derived.by(() => {
    if (total === 0) return 0;
    const crossed = sentFiles.reduce((sum, at) => sum + at, 0);
    return Math.min(100, Math.round((crossed / total) * 100));
  });

  // The picked seat's record, for the take's own notice: a landing arrives as
  // the seat's composer state, and the box reads it from there.
  let read = $state<SessionRead>({ wire: null, refused: null, review: false });
  $effect(() => {
    const seat = picked;
    if (seat === null) return;
    return watchSession(connection, seat, false).subscribe(($next) => {
      read = $next;
    });
  });
  const composer = $derived(composerFrom(read.wire?.composer));

  /** What `forge.toml` set, which a take with no pick of its own records under. */
  const defaults = $derived(connection.settings()?.dictate ?? DEFAULT_AXES);
  let axesEdit = $state<DictateAxes | null>(null);
  let deviceEdit = $state<string | null>(null);
  const axes = $derived(axesEdit ?? axesFor(seatId, defaults));
  const device = $derived(deviceEdit ?? deviceFor(seatId));

  function setAxes(next: DictateAxes): void {
    axesEdit = next;
    if (picked !== null) rememberAxes(seatId, next);
  }

  function setDevice(next: string | null): void {
    deviceEdit = next;
    if (picked !== null) rememberDevice(seatId, next);
  }

  /** The seat a take is addressed to; no take can start while none is picked. */
  const NO_SEAT: SessionSlot = { org: '', project: '', label: '' };
  const landing = new Landing('share');
  let dictateLine = $state<{ tone: string; text: string } | null>(null);

  const dictate = new Dictation({
    connection: () => connection,
    seat: () => picked ?? NO_SEAT,
    surface: 'share',
    shown: () => composer.take !== null,
    options: () => axes,
    device: () => device,
    capture: openCapture,
    onStart: () => {
      dictateLine = null;
      if (picked !== null) landing.arm(seatId, composer.notice);
    },
    // **The take's own start frame feeds the arm its generation**, even on a
    // seat whose record has not drawn the take yet.
    onStarted: (seat, generation) => landing.noteTake(seatKey(seat), generation),
    // **A take the socket killed lands nothing**, so its arm goes with it.
    onDropped: () => landing.drop(),
    onLine: (line) => {
      dictateLine = line;
      landing.drop();
    },
    onRefused: (line) => {
      dictateLine = line;
    },
  });
  // **Closing the sheet abandons a take it began**: Android Back or close
  // unmounts the page, and a take left recording would stream until the
  // server's cap and strand its words (#3221 review).
  abandonOnDestroy(() => dictate);

  const rowPhase = $derived(picked === null ? null : takePhase(dictate, composer.take, picked));
  const rowWire = $derived(picked === null ? null : takeCounts(dictate, picked));
  const rowSilent = $derived(picked === null ? null : takeSilenceLine(dictate, picked));
  const line = $derived(
    dictateLine ?? rowSilent ?? noticeLine(composer.notice, landing.holds(composer.notice)),
  );

  const canSend = $derived(
    phase === 'idle' &&
      picked !== null &&
      (shared.files.length > 0 || text.trim() !== '') &&
      !over &&
      dictate.take === null &&
      !dictate.opening,
  );

  /** A choice is frozen once an upload or a take is under way. */
  const pickerLocked = $derived(phase !== 'idle' || dictate.take !== null || dictate.opening);

  // A landed take puts its words at the end of the box, once - the same rule
  // every surface that dictates follows.
  $effect(() => {
    const seat = picked;
    if (seat === null) return;
    // **Whether this sheet is the one that began the take**, read before
    // placing: the placement spends the arm, and the guard below is about a
    // record re-hand this sheet has no claim on. An arm on ANOTHER seat needs
    // no separate term here: `place` refuses a carried notice under any
    // standing arm (its in-flight rule), so the words never reach this guard
    // (#3221 review).
    const armedHere = landing.armed;
    const words = landing.place(seatId, composer.notice, composer.take?.generation ?? null);
    if (words === null) return;
    // **A carried notice is the record re-handing words to a box this sheet
    // no longer holds**: the share that began the take is gone, and the next
    // share is a fresh sheet for other files, so a re-hand the sheet did not
    // dictate is dropped rather than guessed into its box - the same rule
    // every page that dictates follows. A landing this sheet's own take
    // produced is placed whether the record re-hands it carried or not
    // (#3193): its take's end frame cleared the record's take and it arrives
    // here.
    if (!armedHere && composer.notice?.kind === 'landed' && composer.notice.carried === true) {
      return;
    }
    text = joined(text, words);
    landing.placed(composer.notice);
    field?.focus();
  });

  // **The core's cancelled end is the take's own signal**, and the arm goes
  // with it: nothing landed for that take, so an arm left standing would ride
  // whatever carried notice arrives next. Read from the take's own frame
  // rather than inferred from the record: other answers clear or re-hand the
  // take for reasons that are not an end (a handoff, a compaction, another
  // client sending the seat's words), and the record cannot tell the two
  // apart (#3193 review).
  $effect(() => {
    const seat = picked;
    if (seat === null) return;
    const key = seatId;
    return connection.onMessage((message) => {
      if (message.kind !== 'update') return;
      const [name, payload] = variantOf(message.update);
      if (name !== 'dictate_ended') return;
      // The same slot narrowing take.ts uses: a key that is not a slot names
      // no seat of ours, so no comparison is guessed from it.
      const at = slotOf(message.update);
      if (at === null || seatKey(at) !== key) return;
      const surface = payload['surface'];
      if (surface !== undefined && surface !== 'share') return;
      const outcome = payload['outcome'];
      const cancelled =
        outcome === 'cancelled' ||
        (typeof outcome === 'object' && outcome !== null && 'cancelled' in outcome);
      if (!cancelled) return;
      // **A stale cancelling frame cannot disarm a newer take**: the arm
      // compares the frame's generation with the one it kept.
      const generation = payload['generation'];
      landing.cancelled(key, typeof generation === 'number' ? generation : null);
    });
  });

  /** Abandon this sheet's take: the arm goes with it, as it does everywhere. */
  function dropTake(): void {
    landing.drop();
    dictate.act('cancel');
  }

  /**
   * Upload, then send the prompt.
   *
   * **Words alone skip the upload**: there are no paths to write, so the
   * prompt is the words themselves. With files, **a retry after the upload
   * landed re-sends only the prompt** - the paths are the upload's answer, so
   * they are kept as soon as they arrive; a second upload would write the
   * files again under new names.
   */
  async function send(): Promise<void> {
    if (picked === null) return;
    if (phase === 'uploading' || over) return;
    if (shared.files.length === 0 && text.trim() === '') return;
    const seat = picked;
    phase = 'uploading';
    failure = null;
    if (paths.length === 0 && shared.files.length > 0) {
      resumed = null;
      progress = null;
      sentFiles = [];
      try {
        const answer = await upload(connection, seat, shared.files, uploadId, (message) => {
          if (message.kind === 'begin') {
            uploadId = message.upload_id;
            attempted = message.attempted;
            resumed = message.resumed;
            // **The begin's own offsets are progress too**: the bar starts
            // where the server already stands, and a 0% reading is the bar's
            // floor rather than no bar at all.
            sentFiles = message.received.slice();
            return;
          }
          const next = sentFiles.slice();
          while (next.length <= message.file) next.push(0);
          next[message.file] = message.sent;
          sentFiles = next;
          progress = { file: message.file, sent: message.sent, total: message.total };
        });
        paths = answer.paths;
      } catch (why) {
        failure = why instanceof Error ? why.message : String(why);
        phase = 'failed';
        return;
      }
    }
    try {
      await connection.dispatch(
        {
          prompt_under: {
            key: seat,
            text: composePrompt(text, paths),
            attachments: [],
            uuid: mintPromptId(),
            source: 'you',
          },
        },
        seat,
      );
    } catch (why) {
      // **Only a share with files has an upload to claim.** A words-only send
      // that fails never uploaded anything, and saying it did describes a
      // step that never ran.
      const reason = why instanceof Error ? why.message : String(why);
      failure =
        shared.files.length > 0
          ? `the files are uploaded; the message did not send: ${reason}`
          : `the message did not send: ${reason}`;
      phase = 'failed';
      return;
    }
    sentTo = seat;
    phase = 'done';
  }

  function retry(): void {
    phase = 'idle';
    void send();
  }
</script>

<!-- **One action row, not two.** The field and a take's card are the same row,
     so the mic and the send are drawn once and reused; `live` is what turns
     the mic orange while the take runs (rule 21). -->
{#snippet actsRow(live: boolean)}
  <div class="acts" class:on={live}>
    {#if offered}
      <DictateControl {dictate} />
    {/if}
    <button class="chip add" type="button" disabled={!canSend} onclick={() => void send()}>
      send
    </button>
  </div>
{/snippet}

<main class="wrap share-page">
  <header class="top">
    <h1>share to a seat</h1>
    <button class="chip" type="button" onclick={onclose}>close</button>
  </header>

  {#if shared.error !== null}
    <p class="line bad">The share could not be read: {shared.error}</p>
  {:else if shared.empty || (shared.files.length === 0 && (shared.text ?? '').trim() === '')}
    <!-- **The branch reads the SHARE's facts, never the live draft**: a
         words-only share stays a share when the reader clears the box, and
         emptying it must not unmount the form they are editing. The draft's
         only reader is `canSend`. -->
    <p class="line">This share carried no files.</p>
  {:else if seats.length === 0}
    <p class="line">No seat is running to send to.</p>
  {:else}
    {#if shared.files.length > 0}
      <section class="files" aria-label="the shared files">
        {#each shared.files as file, index (file.path)}
          <div class="file" class:current={phase === 'uploading' && progress?.file === index}>
            <span class="name">{file.name}</span>
            <span class="size">{sizeLabel(file.size)}</span>
          </div>
        {/each}
        <p class="total" class:over>
          {sizeLabel(total)} of {sizeLabel(MAX_SHARE_BYTES)}
          {#if over}<span class="over">
              - one share carries at most {sizeLabel(MAX_SHARE_BYTES)}</span
            >{/if}
        </p>
      </section>
    {/if}

    <div class="seatpick">
      <Picker
        label="to"
        title="choose a seat"
        options={seatOptions}
        value={pickedKey}
        disabled={pickerLocked}
        onchange={(next: string) => {
          pickedKey = next;
        }}
      />
    </div>

    <div class="box">
      {#if dictate.take !== null || dictate.opening}
        <TakeCard
          take={composer.take}
          wire={rowWire}
          phase={rowPhase ?? 'ready'}
          oncancel={dropTake}
          spread
        />
        <!-- **The card is not the whole row.** The mic that started the take
             is the one that finishes it, drawn beside the card as the
             composer draws it beside its own - the same orange live state,
             drawn by `.share-page .acts.on .mic`. -->
        {@render actsRow(true)}
      {:else}
        <Field
          editor="share"
          bind:value={text}
          placeholder={shared.files.length > 0 ? 'say something about the files' : 'say something'}
          rows={3}
          aria={{ label: 'message' }}
          field={(el: HTMLElement | null) => {
            field = el;
          }}
        />
        {@render actsRow(false)}
      {/if}
      {#if line !== null}
        <p class="line {line.tone}">{line.text}</p>
      {/if}
      {#if dictate.panel && picked !== null}
        <DictationPanel
          {connection}
          {axes}
          {defaults}
          bind={composer.bind}
          mode={composer.mode}
          {device}
          onaxes={setAxes}
          ondevice={setDevice}
          onclose={() => {
            dictate.panel = false;
            field?.focus();
          }}
        />
      {/if}
    </div>

    {#if phase === 'uploading' && (paths.length > 0 || shared.files.length === 0)}
      <!-- **The upload already landed, or there was none**: a retry after it
           is the message alone - and a words-only share is the message alone
           from the start - so the last attempt's line and bar must not be
           drawn as if the files were going again. -->
      <p class="line">Sending the message...</p>
    {:else if phase === 'uploading'}
      <!-- **The line and bar draw from the begin onwards**: the percent is
           the true share of bytes crossed (0% included), so the first chunk's
           event moves the bar rather than it appearing then. -->
      <p class="line" id="share-uploading">
        Uploading {shared.files[progress?.file ?? 0]?.name ?? 'the files'} - {percent}%
      </p>
      <!-- The bar's name is the line above it: a progressbar with no
           accessible name is a serious axe failure. **The classes are the
           sheet's own**: the global `.bar` is a padded flex row for the
           footer's meters, and borrowing its name collapsed this bar's
           content box to nothing (#3193 design review). -->
      <div
        class="upload-bar"
        role="progressbar"
        aria-labelledby="share-uploading"
        aria-valuenow={percent}
        aria-valuemin={0}
        aria-valuemax={100}
      >
        <div class="upload-fill" style:width={`${percent}%`}></div>
      </div>
      {#if attempted}
        <p class="line dim">
          {resumed ? "resuming from the server's offsets" : 'starting over from the first byte'}
        </p>
      {/if}
    {:else if phase === 'failed'}
      <p class="line bad">{failure}</p>
      <button class="chip" type="button" onclick={retry}>retry</button>
    {:else if phase === 'done'}
      <p class="line ok">Sent to {seatLabel(sentTo)}</p>
      {#each paths as path (path)}
        <p class="path">{path}</p>
      {/each}
      <button class="chip" type="button" onclick={onclose}>done</button>
    {/if}
  {/if}
</main>

<style>
  h1 {
    font-size: 18px;
    font-weight: 500;
    margin: 0;
  }

  .top {
    display: flex;
    align-items: center;
    justify-content: space-between;
    gap: 14px;
    margin-bottom: 18px;
  }

  .files {
    border: 1px solid var(--line);
    border-radius: 10px;
    background: var(--s1);
    padding: 10px 14px;
    margin-bottom: 14px;
  }

  .file {
    display: flex;
    align-items: baseline;
    justify-content: space-between;
    gap: 14px;
    padding: 5px 0;
    border-bottom: 1px solid var(--line);
    font-size: 14px;
  }

  .file:last-of-type {
    border-bottom: 0;
  }

  .file.current .name {
    color: var(--accent);
  }

  .file .name {
    overflow: hidden;
    text-overflow: ellipsis;
    white-space: nowrap;
  }

  .file .size,
  .total {
    color: var(--dim);
    font-family: var(--mono);
    font-size: 12.5px;
    flex: none;
  }

  .total {
    margin-top: 8px;
  }

  .total.over,
  .over {
    color: var(--bad);
  }

  /* The picker is the shared control; the page spaces it only. */
  .seatpick {
    margin-bottom: 14px;
  }

  .box {
    position: relative;
    border: 1px solid var(--ctl);
    border-radius: 12px;
    background: var(--s1);
    padding: 10px;
  }

  /* **The field's focus is said by the box, as the composer's is by its own**
     (#3193 design review, WCAG 2.4.7): the textarea drops its outline so the
     ring is drawn once, on the surface that holds the caret. **The ring is
     the house's 2px accent**, not the 1px border alone: a slate->accent
     border change is a 2.06:1 same-pixel shift, under WCAG 2.2 AA 2.4.11's
     3:1 for the focus mark. The composer's shared 1px `.surf` mark is
     unchanged here; its upgrade is filed separately (rule 16). */
  .box:focus-within {
    border-color: var(--accent);
    outline: 2px solid var(--accent);
    outline-offset: 2px;
  }

  .acts {
    display: flex;
    align-items: center;
    justify-content: flex-end;
    gap: 10px;
    margin-top: 8px;
  }

  /* **The sheet's own names, and no padding**: the global `.bar` is a padded
     flex row, and sharing its name collapsed this bar's box so its fill drew
     nothing (#3193 design review). */
  .upload-bar {
    height: 4px;
    margin-top: 8px;
    border-radius: 2px;
    background: var(--s3);
    overflow: hidden;
  }

  .upload-bar .upload-fill {
    height: 100%;
    background: var(--accent);
    transition: width 120ms linear;
  }

  .line {
    margin: 10px 0 0;
    font-size: 13.5px;
  }

  .line.bad {
    color: var(--bad);
  }

  .line.ok {
    color: var(--ok);
  }

  .line.dim {
    color: var(--dim);
  }

  .path {
    margin: 4px 0 0;
    color: var(--muted);
    font-family: var(--mono);
    font-size: 12.5px;
    overflow-wrap: anywhere;
  }

  /* The field is the composer's, whose own styling lives in the composer's
     scoped block; on this page it is the sheet's box that dresses it. */
  .box :global(textarea) {
    width: 100%;
    min-height: 64px;
    padding: 4px 2px;
    border: 0;
    outline: none;
    resize: none;
    background: transparent;
    color: var(--text);
    font: inherit;
    line-height: 1.5;
  }

  .box :global(textarea::placeholder) {
    color: var(--dim);
  }

  /* The UA fills a button; the sheet draws its pills on the box's ground. */
  button.chip {
    min-height: 44px;
    padding: 0 16px;
    background: transparent;
    cursor: pointer;
  }

  button.chip.add {
    color: var(--accent);
    border-color: rgba(244, 118, 0, 0.45);
  }

  button.chip[disabled] {
    color: var(--dim);
    border-color: var(--line);
    cursor: default;
  }

  @media (pointer: coarse) {
    button.chip {
      min-height: 44px;
    }
  }
</style>
