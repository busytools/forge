<script lang="ts">
  import { untrack } from 'svelte';
  import type { UnlistenFn } from '@tauri-apps/api/event';

  import Chat from '../chat/Chat.svelte';
  import type { Attempt } from '../connect/attempt';
  import { boxKey } from '../composer/box.svelte';
  import Composer from '../composer/Composer.svelte';
  import { holdDeviceFor } from '../composer/dictation';
  import { onShellMicAwake, setShellMicHidden } from '../composer/mic-shell';
  import { dictationOffered } from '../composer/view';
  import { readArchived } from '../board/archive';
  import { watchBoard } from '../board/live';
  import Connect from '../connect/Connect.svelte';
  import Fixture from '../dev/Fixture.svelte';
  import Files from '../files/Files.svelte';
  import Board from '../board/Board.svelte';
  import Extensions from '../extensions/Extensions.svelte';
  import Document from '../doc/Document.svelte';
  import Home from '../home/Home.svelte';
  import type { HomeRead } from '../home/live';
  import type { HomeWire } from '../wire/home';
  import type { BoardRead } from '../wire/board';
  import Models from '../models/Models.svelte';
  import { notePerfSurface, perfSurface } from '../perf';
  import { subjectKey } from '../protocol';
  import { watchReturn } from '../connect/resync';
  import Review from '../review/Review.svelte';
  import { lastSeat, shownSeat, titleFor, type Route } from '../routes';
  import Session from '../session/Session.svelte';
  import Share from '../share/Share.svelte';
  import { pendingShare } from '../share/pending';
  import type { Shared } from '../share/upload';
  import { report, type Connection } from '../socket';
  import type { ClientSettings } from '../wire/types';

  let {
    route,
    settings,
    address,
    home,
    failure,
    connected,
    connection,
    notice,
    sessionNotice = null,
    sessionNoticeSpoken = null,
    onconnect,
  }: {
    route: Route;
    settings: ClientSettings;
    address: string;
    home: HomeRead;
    /** Why the launch did not open the home, for the door to draw. */
    failure: Extract<Attempt, { ok: false }> | null;
    /** A socket is open, whether or not its first read has come back. */
    connected: boolean;
    /** The connection the pages read through, which a session page subscribes on. */
    connection: Connection | null;
    /**
     * The line the door draws, already worded: the protocol-skew message, or
     * a settings frame this client could not read. The shell hands it down
     * because only the shell watches either appear and clear, and the shell
     * stands down on this route so this is the door's own copy. `null` when
     * there is neither.
     */
    notice: string | null;
    /**
     * The same line for a session page, which draws it in its rail footer:
     * the shell's strip is in-flow, and a session page is `100dvh`, so the
     * strip there is a page that scrolls. `null` on every other route.
     */
    sessionNotice?: string | null;
    /**
     * The same line with its moving age left out, for the rail's live
     * region: the visible line keeps the age, and the announcement hears
     * only what changed. `null` when the line has nothing that moves, and
     * the rail renders it plainly.
     */
    sessionNoticeSpoken?: string | null;
    onconnect: (connected: Extract<Attempt, { ok: true }>) => void;
  } = $props();

  /**
   * Whether this install can dictate, which is the home's read rather than the
   * seat's: the engine is process-wide, and the page's own wire carries it.
   */
  const dictate = $derived(home.wire === null ? false : dictationOffered(home.wire.dictate));
  // The switch is speech out only, so the gate is `[tts]` and nothing of
  // dictation's.
  const voice = $derived(home.wire !== null && home.wire.voice.enabled);

  // A global page's seat-addressed action - the speaking preview - plays on
  // the seat the reader was last on.
  $effect(() => {
    const seat = shownSeat(route);
    if (seat !== null) lastSeat.set(seat);
  });

  /**
   * The board's own read (#2517): the session rail and the board page draw
   * its rows, schedules and connector sets, for ONE project. **Only those
   * routes hold it** - the home is the fleet glance, and a page that draws no
   * board must not pay for one.
   */
  let board = $state.raw<BoardRead>({ wire: null, refused: null });

  /**
   * The last home wire drawn.
   *
   * Svelte 5.58.1 defers a block's DOM commit in synchronous mode, so the
   * child Home still mounted in a leaving branch can receive its prop update
   * after `home.wire` turns null and before that branch is removed. Handing
   * it the wire it was already drawing keeps the child mounted on a real
   * record until the commit removes it.
   */
  let lastHomeWire = $state.raw<HomeWire | null>(null);
  $effect(() => {
    if (home.wire !== null) lastHomeWire = home.wire;
  });

  /** The project whose board a route draws, `null` for a route that draws none. */
  function boardProjectOf(at: Route): { org: string; name: string } | null {
    if (at.name === 'session') return { org: at.slot.org, name: at.slot.project };
    if (at.name === 'board') return { org: at.org, name: at.project };
    return null;
  }

  /**
   * The route's board subject as its key. **Session and board are one
   * reader**: a move between them, or a seat move inside one project, keeps
   * the key and must not close and re-open a 640 KB subscription. A route
   * that draws no board has none.
   */
  const boardScope = $derived.by(() => {
    const project = boardProjectOf(route);
    return project === null ? null : subjectKey({ board: project });
  });
  $effect(() => {
    const scope = boardScope;
    const open = connection;
    if (scope === null || open === null) return;
    // **The route is read untracked**: this effect depends on the subject
    // key above, so the current project is read without making every route
    // move a dependency. The scope already changes when the project does.
    const project = untrack(() => boardProjectOf(route));
    if (project === null) return;
    return watchBoard(open, project).subscribe(($next) => {
      board = $next;
    });
  });

  // **The shown seat is the route's, not the subscription's.** The server
  // spends a seat's marks on this message, so a client that keeps every
  // visited seat subscribed says which one the reader is actually on. A
  // reconnect re-sends it from the connection's own memory.
  $effect(() => {
    if (connection === null) return;
    connection.showing(shownSeat(route));
  });

  // **A return from the background probes the link and reads nothing.** The
  // visibility signal is every build's; the shell adds the mobile resume,
  // which Android needs because its window never reports focus. The deltas
  // kept flowing while the page was away, so the probe is the whole of what a
  // return asks: a dead socket becomes the reconnect, and the reconnect is
  // owed the whole read (rule 32).
  $effect(() => {
    const open = connection;
    if (open === null) return;
    return watchReturn(open);
  });

  /**
   * The board's edits, sent over the socket as commands: the user's own
   * moves, app-level (no seat routes them), each carrying its project.
   * Without a connection the page's controls draw and do nothing.
   */
  function boardAct(command: Record<string, Record<string, unknown>>): void {
    void connection?.dispatch(command);
  }

  /**
   * The share the sheet draws with none waiting: a route visit with no share
   * behind it. Typed as the page's own `Shared`, so a new field is widened in
   * one place rather than re-declared here.
   */
  const noShare: Shared = { files: [], error: null, empty: false, text: null };

  /** Close the share sheet: back the way the reader came, or home from a deep link. */
  function closeShare(): void {
    if (history.length > 1) history.back();
    else location.assign('/');
  }

  // The tab's name follows what is on screen: forge at the home, the seat's
  // project on a session, and its label too when it is a thread's.
  //
  // **And the frame probe learns where the page is** (perf.ts): every
  // record it writes names the surface and the seat it was measured on, so
  // the same effect carries both - they are two readings of one fact.
  $effect(() => {
    document.title = titleFor(route);
    const where = perfSurface(route);
    notePerfSurface(where.surface, where.session);
  });

  /**
   * **The microphone is held for the page that takes typing**, so its first
   * press records from the press rather than opening a device under it. The
   * hold follows the seat's own pick, and none is taken while dictation is
   * not offered - a switched-off install must not light the indicator - so
   * it lands as the mic is drawn and moves with the seat.
   *
   * **And it follows the screen.** The page is the only side that can see
   * its own visibility, and the shell is the only side that can see the
   * screen (a locked one delivers no audio), so the page states its own
   * reading here and the shell applies both rules: the hold does not exist
   * behind a hidden window or a locked screen. Both coming back re-hold,
   * because a surface that still offers dictation is the page's to know.
   */
  $effect(() => {
    if (!dictate) return;
    // Every page whose boxes carry a mic: the session's composer, the review
    // page's two halves, the document viewer, and the files page - whose
    // comment, reply, edit and summary boxes all wear one (the orchestrator's
    // gate, 2026-10-17: the files route was missing and its first press
    // opened a device under the box).
    let seat: string | null = null;
    if (
      route.name === 'session' ||
      route.name === 'review' ||
      route.name === 'doc' ||
      route.name === 'files'
    ) {
      seat = boxKey(route.slot);
    }
    // **The share sheet dictates without a seat of its own at this level**:
    // its seat is picked inside the page, so no device is held for it and a
    // press opens cold. Its hide reading is still this effect's to state, and
    // the sheet commonly mounts after another app's share put forge in the
    // background - without clearing that stale reading the shell answers every
    // press with "the microphone is away" (#3193).
    const clearsHidden = route.name === 'share';
    // **The hide releases and the show re-holds**, and the hold itself says
    // the page is visible, so the two readings can never cross.
    const sync = (): void => {
      if (document.hidden) void setShellMicHidden(true);
      else if (seat !== null) holdDeviceFor(seat);
      else if (clearsHidden) void setShellMicHidden(false);
    };
    sync();
    document.addEventListener('visibilitychange', sync);

    // **The screen's lock is the shell's**, and this is its way back: the
    // shell says it is awake, and a route that still offers dictation takes
    // the hold up again. A refused listen is retried by the next run of this
    // effect, the next route, rather than killing the route in silence.
    let live = true;
    let stop: UnlistenFn | null = null;
    void onShellMicAwake(() => {
      if (seat !== null) holdDeviceFor(seat);
    })
      .then((off) => {
        if (live) stop = off;
        else off();
      })
      .catch((why: unknown) => report('the microphone wake route did not open', why));
    return () => {
      live = false;
      stop?.();
      document.removeEventListener('visibilitychange', sync);
    };
  });
</script>

{#if route.name === 'connect'}
  <Connect {settings} initialAddress={address} launchFailure={failure} {notice} {onconnect} />
{:else if route.name === 'home'}
  {#if (home.wire !== null || home.failed !== null || home.refused !== null) && (home.heldPatches ?? []).length > 0}
    <!-- Rule 25: a frame this client cannot read is kept and said, never
         dropped in silence - and a failed read is no reason to stop saying
         it, so this draws outside the wire branch. **A patch held while the
         first read is still in flight is not a failure**: the answer on its
         way carries it, so it is not drawn as one. -->
    <p class="pending">
      {home.heldPatches?.length} server update{(home.heldPatches?.length ?? 0) === 1 ? '' : 's'} for the
      home could not be read and
      {(home.heldPatches?.length ?? 0) === 1 ? 'was' : 'were'} kept
    </p>
  {/if}
  {#if home.wire}
    {#if home.catchingUp}
      <!-- The stream skipped a version: the record is still drawn, and this
           says the figures may be a beat behind while one whole read lands. -->
      <p class="pending">Catching up with the server...</p>
    {/if}
    <Home wire={home.wire ?? lastHomeWire} {address} mark={settings.mark} {connection} />
  {:else if home.refused}
    <!-- The server turned the subscription down, in its own words. Handing
         the door back here would say the address was wrong, which is the one
         thing it is not. -->
    <main class="wrap">
      <p class="pending">This forge would not answer for the home: {home.refused}</p>
    </main>
  {:else if home.failed}
    <!-- The read landed and this client could not draw it: its own state,
         not an empty home and not a wait. -->
    <main class="wrap">
      <p class="pending">This forge sent a home this client could not read: {home.failed}</p>
    </main>
  {:else if connected}
    <!-- Connected, and the first read has not come back. It is its own
         state: handing the door back here re-renders a fresh form with the
         address reset, and a second Enter would open a second socket. -->
    <main class="wrap"><p class="pending">Reading the fleet...</p></main>
  {:else}
    <!-- No server has answered, and the app's only input is its URL: the
         connect screen stays rather than a page falling back to bundled
         data. -->
    <Connect {settings} initialAddress={address} launchFailure={failure} {notice} {onconnect} />
  {/if}
{:else if route.name === 'board'}
  {#if home.wire !== null}
    <!-- One project's board, a takeover over wherever the reader was: the
         top bar's back and done return through history. The page reads the
         board subject for its rows; the home snapshot beside it supplies the
         seats and the counters. -->
    <Board
      wire={home.wire}
      {board}
      org={route.org}
      project={route.project}
      onact={boardAct}
      notice={home.report}
      {connection}
      dictation={dictate}
      onarchived={() =>
        connection === null
          ? Promise.resolve({ wire: null, refused: 'not connected' })
          : readArchived(connection)}
    />
  {:else if home.refused}
    <!-- The board's own read has its own refusal in the page; this branch is
         the HOME read it also needs (the seats and the counters), and one the
         server turned down leaves it with nothing to draw - saying so is not
         the same page as never having read. -->
    <main class="wrap">
      <p class="pending">This forge would not answer for the home: {home.refused}</p>
    </main>
  {:else if home.failed}
    <main class="wrap">
      <p class="pending">This forge sent a home this client could not read: {home.failed}</p>
    </main>
  {:else if connected}
    <main class="wrap"><p class="pending">Reading the fleet...</p></main>
  {:else}
    <Connect {settings} initialAddress={address} launchFailure={failure} {notice} {onconnect} />
  {/if}
{:else if route.name === 'fixture' && import.meta.env.DEV}
  <!-- Behind the same guard as the loader: the connect screen stays the front
       door in every build, and the route renders nothing without it. -->
  <Fixture />
{:else if route.name === 'session'}
  {#if connection !== null && home.wire !== null}
    <!-- Both columns the session page draws are handed over HERE, and this is
         the only place that does it. The page takes them as snippets rather
         than importing them, so one it is not given is a column that draws
         nothing at all: no loading row, no empty copy, no way to tell a
         missing column from a quiet one. It is also where the composer's
         presence decides whether this client can answer the prompts it
         shows; absent it, the seat is subscribed as an observer. -->
    <!-- **Not keyed on the seat, deliberately.** A palette switch moves the
         route in place and the page keeps its instance - which is the
         contract, not an oversight: a visited seat keeps its subscription
         (the maintainer, 2026-10-25), so returning to one sends nothing; a remount
         would tear the page's readers down and make the return re-ask. The
         page's per-seat facts are `$derived` from (wire, slot) and move with
         the prop; `railMode` and `leftChosen` are the reader's own
         preferences and persist by design. -->
    <Session
      slot={route.slot}
      {connection}
      wire={home.wire}
      {board}
      mark={settings.mark}
      notice={sessionNotice}
      noticeSpoken={sessionNoticeSpoken}
    >
      {#snippet conversation(props)}
        <Chat {...props} />
      {/snippet}
      {#snippet composer(props)}
        <Composer {...props} dictation={dictate} {voice} />
      {/snippet}
    </Session>
  {:else if home.refused}
    <main class="wrap">
      <p class="pending">This forge would not answer for the home: {home.refused}</p>
    </main>
  {:else if home.failed}
    <main class="wrap">
      <p class="pending">This forge sent a home this client could not read: {home.failed}</p>
    </main>
  {:else if connected}
    <!-- Connected, and the fleet has not been read yet. The session page's
         rail and four of its inspector sections are the home's, so handing it
         one that has not arrived would draw them empty rather than pending. -->
    <main class="wrap"><p class="pending">Reading the fleet...</p></main>
  {:else}
    <!-- No server has answered, so there is no seat to draw and the app's
         only input is its URL. -->
    <Connect {settings} initialAddress={address} launchFailure={failure} {notice} {onconnect} />
  {/if}
{:else if route.name === 'review'}
  {#if connection !== null}
    <!-- The page subscribes the seat itself, as the models page subscribes its
         own subject: its states (a refused seat, the two halves failing apart,
         nothing filed) belong to it and nothing outside it draws them. Its
         comment box carries the same dictation control the composer does, so
         the install's own answer comes down with it. -->
    <Review {connection} slot={route.slot} dictation={dictate} />
  {:else}
    <Connect {settings} initialAddress={address} launchFailure={failure} {notice} {onconnect} />
  {/if}
{:else if route.name === 'files'}
  {#if connection !== null}
    <!-- The page subscribes the seat itself, as the review page does: its
         tree follows the seat - a thread's worktree, the orchestrator's
         checkout - and its states belong to it. -->
    <Files {connection} slot={route.slot} dictation={dictate} />
  {:else}
    <Connect {settings} initialAddress={address} launchFailure={failure} {notice} {onconnect} />
  {/if}
{:else if route.name === 'share'}
  {#if connection !== null && home.wire !== null}
    <!-- The share sheet: the files another app handed forge, the seat they go
         to, and the words that ride with them. Its seat list is the roster's,
         and its own read of the picked seat is the page's. **Keyed on the
         share**: a second share while the sheet is open is a new sheet, not
         the last one's sent state over new files. -->
    {#key $pendingShare}
      <Share
        {connection}
        seats={home.wire.agents.map((agent) => agent.slot)}
        shared={$pendingShare ?? noShare}
        {dictate}
        preselect={$lastSeat}
        onclose={closeShare}
      />
    {/key}
  {:else if home.refused}
    <!-- A refused home read is an answer, not a silence: the sheet says
         why rather than waiting on a fleet that will never arrive. -->
    <main class="wrap">
      <p class="pending">This forge would not answer for the home: {home.refused}</p>
    </main>
  {:else if home.failed}
    <!-- The read landed and this client could not draw it: the sheet's own
         state, not an endless wait on a fleet it cannot read. -->
    <main class="wrap">
      <p class="pending">This forge sent a home this client could not read: {home.failed}</p>
    </main>
  {:else if connected}
    <main class="wrap"><p class="pending">Reading the fleet...</p></main>
  {:else}
    <Connect {settings} initialAddress={address} launchFailure={failure} {notice} {onconnect} />
  {/if}
{:else if route.name === 'models'}
  {#if connection !== null}
    <!-- The page subscribes the catalogue itself and reads the connection
         directly: its own state (loading, refused, the four sections) is the
         page's, and nothing outside it draws any of it. -->
    <Models {connection} mark={settings.mark} />
  {:else}
    <Connect {settings} initialAddress={address} launchFailure={failure} {notice} {onconnect} />
  {/if}
{:else if route.name === 'extensions'}
  {#if connection !== null && home.wire !== null}
    <!-- The page subscribes the inventory itself. The roster rides in
         because the install scope picker targets a declared project, and a
         path the server cannot resolve from `forge.toml` is not a target it
         accepts. -->
    <Extensions
      {connection}
      mark={settings.mark}
      projects={home.wire.projects.map((row) => row.project)}
    />
  {:else if home.refused}
    <main class="wrap">
      <p class="pending">This forge would not answer for the home: {home.refused}</p>
    </main>
  {:else if home.failed}
    <main class="wrap">
      <p class="pending">This forge sent a home this client could not read: {home.failed}</p>
    </main>
  {:else if connection !== null}
    <main class="wrap"><p class="pending">Reading the fleet...</p></main>
  {:else}
    <Connect {settings} initialAddress={address} launchFailure={failure} {notice} {onconnect} />
  {/if}
{:else if route.name === 'doc'}
  {#if connection !== null}
    <!-- The viewer asks the connection for the document itself: the route
         is the address, and the read is the page's own. `handoff` is the
         parked call's id, absent on a deep link - the done answers it when
         it is there. -->
    <Document
      slot={route.slot}
      path={route.path}
      reviewable={route.reviewable}
      handoff={route.handoff ?? null}
      {connection}
      dictation={dictate}
    />
  {:else}
    <Connect {settings} initialAddress={address} launchFailure={failure} {notice} {onconnect} />
  {/if}
{:else}
  <main class="wrap">
    <p class="pending">
      That is not a page forge serves. The home is at <a href="/">/</a>, a session at
      <code>/session/&lt;org&gt;/&lt;project&gt;/&lt;label&gt;</code>, its review at
      <code>/session/&lt;org&gt;/&lt;project&gt;/&lt;label&gt;/review</code>, and the models at
      <code>/models</code>.
    </p>
  </main>
{/if}

<style>
  .pending {
    color: var(--muted);
    font-size: var(--fs-base);
    margin-top: 12vh;
    text-align: center;
  }

  a {
    color: var(--accent);
  }

  code {
    font-family: var(--mono);
    color: var(--text);
  }
</style>
