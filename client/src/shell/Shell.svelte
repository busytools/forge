<script lang="ts">
  import { onDestroy, onMount, untrack } from 'svelte';
  import { get } from 'svelte/store';

  import { observeAttention, pageWatched } from '../attention';
  import { span } from '../components/age';
  import Sprite from '../components/Sprite.svelte';
  import { DEFAULT_ADDRESS, displayAddress, type Attempt } from '../connect/attempt';
  import { boot } from '../connect/boot';
  import { RETURN_HIDE_MS } from '../connect/resync';
  import {
    movedParameter,
    rememberedAddress,
    rememberAddress,
    serverParameter,
  } from '../connect/remembered';
  import { watchHome, type HomeRead } from '../home/live';
  import { isLiveDocPanelState } from '../doc/panel-owner';
  import { watchVaultEnrolment } from '../biometric/vault-enrolment';
  import { askState, deliverAsk, deliverWait, rising, waitsRising, waitRows } from '../notify';
  import { rememberBoot } from '../composer/landing';
  import { launchShare, pendingShare, readyForShares, watchShares } from '../share/pending';
  import { noteSeatClick, setPerfSocket } from '../perf';
  import { platform } from '../platform';
  import { skewMessage, subjectKey, type Skew } from '../protocol';
  import {
    currentRoute,
    goTo,
    hrefFor,
    isDocPanelState,
    parseRoute,
    routeForPop,
    shownSeat,
    type Route,
  } from '../routes';
  import { forgetClosed, removedLanding, watchReleases, watchRemovals } from '../session/close';
  import { releaseSeat } from '../session/live';
  import { silenceOf } from '../silence';
  import type { Connection, ConnectionStatus } from '../socket';
  import { applySettings } from '../theme';
  import { watchUpdate } from '../update/state';
  import { DEFAULT_SETTINGS, type ClientSettings, type SessionSlot } from '../wire/types';
  import { clientAxes, ownSettingsFrame, settingsFrame } from './settings-frame';
  import { installBrowser, uninstallBrowser } from '../browser/surface.svelte';
  import { installTerminalSurface } from '../terminal/surface.svelte';
  import { forgetVoices } from '../voice/registry';
  import Router from './Router.svelte';

  // The connect screen is the front door: it is the first thing a person
  // meets, and a deep link is the one reason to open anywhere else. So the
  // root is what launches - it opens the door when there is nothing to open on
  // - and the URL is moved to `/connect` so a reload lands in the same place.
  const opened = parseRoute(location.pathname);
  const onDoor = opened.name === 'home';
  // Read once, at launch. The address the app opens on is also the one the
  // door's field carries, whether or not there was one to open on. **A
  // `?server=` parameter is THIS launch's instruction** - an app opened
  // already pointed at a forge - so it outranks the remembered address.
  const remembered = rememberedAddress();
  const named = serverParameter(location.search);

  // The route lives in `routes.ts`'s store, so a component that moves the
  // reader (an ask's Open, a close) sets the RICH route - the URL round-trip
  // would drop the fields an address cannot carry.
  currentRoute.set(onDoor ? { name: 'connect' } : opened);
  const route = $derived($currentRoute);
  // **A share is delivered once**: leaving the sheet drops it, so a later
  // connect (or any other move back to `/share`) cannot resurrect a share
  // the reader is done with. The clear is on the way OUT, not on every route
  // that is not `share` - the launch sets the store before `boot()` finishes,
  // and a notification or a connect in that window moves the route while the
  // shared files are still the ones about to be drawn.
  let shown: Route['name'] | null = null;
  $effect(() => {
    const name = $currentRoute.name;
    if (shown === 'share' && name !== 'share') pendingShare.set(null);
    shown = name;
  });
  let settings = $state<ClientSettings>(DEFAULT_SETTINGS);
  let address = $state(named ?? remembered ?? DEFAULT_ADDRESS);
  let home = $state<HomeRead>({ wire: null, refused: null, failed: null, report: null });
  // Raw, so the connection is handed around as the object it is rather than
  // as a reactive proxy of it.
  let connection = $state.raw<Connection | null>(null);
  /** The terminal link's listeners for the connection it was made for. */
  let stopTerminal: (() => void) | null = null;
  /** The share listener, once it is registered. */
  let stopShares: (() => void) | null = null;
  let connectionStatus = $state<ConnectionStatus>('connecting');
  /**
   * The shell's own clock, for the silence line.
   *
   * One second is the grain of the word it draws (`span` spells minutes and
   * hours) and nothing else here reads it, so a tick costs a `Date.now()` and
   * a derived that is usually `null`.
   */
  let nowAt = $state(Date.now());
  let ticker: ReturnType<typeof setInterval> | null = null;
  /**
   * When the link last delivered, as the connection reports it.
   *
   * **State rather than a polled getter.** A pong moves no state a page
   * tracks, and the shell forwards the browser's and terminal's binary frames
   * on events of their own, so a derived reading `lastHeard()` would keep its
   * old answer until the one-second tick - a minute in a throttled tab. The
   * connection's `onHeard` is the edge; this is the value it lands in.
   */
  let heardAt = $state<number | null>(null);
  /**
   * What the live connection's greeting said this client's protocol does not
   * agree with, or `null`. Set from the connection rather than from the
   * attempt that took it, because a page left open across a forge upgrade
   * meets the skew again on the reconnect.
   */
  let skew = $state<Skew | null>(null);
  let failure = $state<Extract<Attempt, { ok: false }> | null>(null);
  // A named or remembered address is a claim that something is there to try,
  // so it is tried before there is a page to draw - a door drawn over an
  // attempt in flight offers a second Connect over a socket already opening.
  let booting = $state(onDoor && (named ?? remembered) !== null);
  /**
   * Whether a read has landed since the connection last opened.
   *
   * A reopen re-asks and the server encodes the home by reading each
   * project's working tree, so there is a window after `onopen` where the
   * page is drawing pre-drop rows. Clearing the notice on `open` would hide
   * exactly that window, which is the one place a reader cannot tell the
   * difference between stale and current.
   */
  let settled = $state(false);

  /**
   * A return to a visible page is not silence, and a blink is not a return.
   *
   * A parked page's timers stop with it, and its clock would otherwise
   * measure the whole hide before the next frame lands. **Only a hide the
   * return probe also counts** (`RETURN_HIDE_MS`): a brief alt-tab leaves
   * the page's frames current, and re-arming the bound for it would hide a
   * line that is still true.
   */
  let hiddenAt: number | null =
    typeof document !== 'undefined' && document.hidden ? Date.now() : null;

  function awake(): void {
    if (document.hidden) {
      hiddenAt = Date.now();
      return;
    }
    const since = hiddenAt;
    hiddenAt = null;
    if (since === null || Date.now() - since < RETURN_HIDE_MS) return;
    heardAt = Date.now();
  }

  onMount(() => {
    ticker = setInterval(() => {
      nowAt = Date.now();
    }, 1_000);
    document.addEventListener('visibilitychange', awake);
    // Nothing to open on, so the door, at the URL that names it. **A named
    // server keeps its URL**: the parameter is what a reload re-prefills
    // from, and moving the URL to `/connect` would drop it.
    if (onDoor && remembered === null && named === null) {
      history.replaceState(null, '', hrefFor({ name: 'connect' }));
    }
    // **The share listener goes up before the launch's share is asked for.**
    // A warm share can arrive while `client_share_take` is in flight, and its
    // only door into the page is this listener; asking first would leave the
    // window this closes open. A listener that cannot be registered is said
    // rather than swallowed, and does not hold the launch.
    void (async () => {
      let stop = () => {};
      let listening = false;
      try {
        stop = await watchShares();
        listening = true;
      } catch (why) {
        console.warn('the share listener could not be registered', why);
      }
      if (destroyed) {
        stop();
        return;
      }
      stopShares = stop;
      // **The page's listener is what a warm share is pushed to, so it is
      // announced before the launch's share is asked for**: the Kotlin half
      // buffers a share until this arrives rather than emitting it into a
      // webview that has no listener yet. **Only a listener that is up may be
      // announced** - announcing without one arms the very swallow this
      // exists to prevent, and a listener that failed leaves the share
      // buffered for the next ask instead.
      if (listening) await readyForShares();
      await open();
    })();
    // Once per launch, whatever route it opened on - the notice draws wherever
    // the home does, and a check the reader has to revisit the home for is a
    // check that is not made.
    void watchUpdate();
  });

  // The connection is the shell's: left open past it, it reconnects to a forge
  // nothing is drawing, for as long as the process lives. `destroyed` is what
  // a launch still in flight checks, since it resolves after this has run.
  let destroyed = false;
  onDestroy(() => {
    destroyed = true;
    if (ticker !== null) clearInterval(ticker);
    document.removeEventListener('visibilitychange', awake);
    uninstallBrowser();
    stopTerminal?.();
    stopShares?.();
    setPerfSocket(null);
    connection?.close();
  });

  /**
   * Whether a notification click has already routed this page while its
   * launch was booting; the newer explicit route outranks the launch target.
   */
  let routedByNotification = false;

  /**
   * Open on the remembered address: the home when something answers there,
   * and the door carrying the reason when nothing does.
   *
   * No `go` on the way to the home, because a launch from the root is already
   * addressed at `/` and pushing it would put a second entry of the same page
   * behind the reader.
   */
  async function open() {
    // **A notification tap that launched the app named its seat before this
    // page existed**, so it is asked for rather than waited on as an event.
    // A launch that cannot read it is still a launch: the ask answers `None`
    // for that, and for every launch no tap opened.
    //
    // **A share that launched the app is asked for the same way**, and it
    // outranks the tap: the person shared a file into forge, which is the
    // page they are waiting for.
    const [target, share] = await Promise.all([platform().takeLaunchRoute(), launchShare()]);
    // What a connection taken while this is in flight is measured against.
    const held = connection;
    // The parameter first, then the memory: both are this launch's target.
    const launched = await boot(opened, named ?? remembered);
    booting = false;
    if (destroyed) {
      // The shell went while the launch was in flight, so nothing would draw
      // through this connection.
      launched.connected?.connection.close();
      return;
    }
    if (connection !== held) {
      // A submit is a person acting on what is in front of them and a launch is
      // the app guessing, so theirs is the one to keep. The launch's socket
      // goes with its result: nothing would ever draw from it.
      launched.connected?.connection.close();
      return;
    }
    failure = launched.failure;
    if (launched.connected) take(launched.connected);
    if (share || get(pendingShare) !== null) {
      // **A share outranks both**: the person handed forge a file and the
      // sheet is where it goes. **A warm share that arrived while the boot
      // was in flight is a share too**: its listener already moved the
      // reader to `/share`, and the launch's own route guess must not move
      // them off the file they just shared. A push onto the sheet the reader
      // is already on would leave a second entry of the same page behind them.
      if (get(currentRoute).name !== 'share') goTo({ name: 'share' });
    } else if (target !== null && !routedByNotification) {
      // **The target a tap named outranks the home the launch would land
      // on**: the person asked for it, and the launch's own route is only a
      // guess. A wait opens its board, an ask its seat. A click that routed
      // while this boot was in flight is newer and keeps its route.
      goTo(target);
    } else if (launched.route !== null && !routedByNotification) {
      // `null` is a route the app was addressed at. A launch opens the socket
      // its page reads but leaves the page itself alone.
      currentRoute.set(launched.route);
    }
  }

  // **The settings frame is the one writer of the client's axes.** The
  // greeting still carries them for the pre-attach handshake, but only this
  // path applies them, so a reload can re-theme an open page without a
  // reconnect and nothing applies a stale pair twice.
  $effect(() => {
    const axes = clientAxes($settingsFrame);
    if (axes === null) return;
    if (
      settings.mark !== axes.mark ||
      settings.theme !== axes.theme ||
      settings.font !== axes.font
    ) {
      settings = { ...settings, ...axes };
    }
  });

  $effect(() => {
    applySettings(settings, document.documentElement);
  });

  $effect(() => {
    // Back and forward are the URL's own move, so the address is re-parsed
    // there - which is where a hand-off's flag and parked id fall away. A
    // same-URL pop is not a move: the document panel's own history entry
    // sits at the document's address, and re-parsing it would drop the
    // hand-off the viewer is already showing.
    const restore = () => {
      // A document panel entry is stepped over only when no live viewer owns
      // it: a stale entry the viewer left buried when the route moved, or an
      // older panel entry a later open pushed over. A nested overlay closing
      // pops back onto the live panel entry, and the mounted viewer owns it,
      // so the page must not step off it or drop the panel.
      if (isDocPanelState(history.state) && !isLiveDocPanelState(history.state)) {
        history.back();
        return;
      }
      currentRoute.set(routeForPop(get(currentRoute), location.pathname));
    };
    addEventListener('popstate', restore);
    return () => removeEventListener('popstate', restore);
  });

  /**
   * The home's subscription, which lives as long as the shell does: the home
   * is the page behind every other.
   *
   * The wire survives a drop. What does not survive it is the claim that the
   * page is current, so the status is watched in the same effect: without it
   * a page keeps drawing pre-drop data with nothing saying so, for as long as
   * the backoff takes and every retry after it.
   */
  $effect(() => {
    const open = connection;
    if (open === null) return;
    connectionStatus = open.status();
    skew = open.skew();
    heardAt = open.lastHeard();
    const stopHeard = open.onHeard((at) => {
      heardAt = at;
    });

    const stopHome = watchHome(open).subscribe(($home) => {
      home = $home;
      if ($home.wire !== null) {
        settled = true;
        // The roster catching up is a home read like any other: a closed
        // seat that has landed (asleep, or gone) drops its mark the moment
        // the wire says so, which is what takes the row's "going to sleep"
        // away. Waiting on a removal frame instead left the words up until
        // a reload for every close that lands by sleeping (#1712).
        forgetClosed($home.wire);
      }
    });
    const stopStatus = open.onStatus((next) => {
      connectionStatus = next;
      if (next !== 'open') settled = false;
    });
    // A greeting lands after the socket opens and changes no status, so the
    // status alone would never announce a skew - and a reconnect after a
    // forge upgrade is exactly where one appears or clears.
    const stopGreetings = open.onMessage((message) => {
      if (message.kind === 'greeting') skew = open.skew();
    });
    // The vault's own lifecycle: a rotated refresh token rewrites the sealed
    // bytes (or locks the session), a lock drops the held material, and a
    // revoked enrolment drops it too.
    const stopVault = watchVaultEnrolment(open);
    return () => {
      stopHome();
      stopStatus();
      stopGreetings();
      stopVault();
      stopHeard();
    };
  });

  /** The asks already announced, so a re-read of the roster is not news. */
  const asks = askState();

  /**
   * Whether this page has the person's attention.
   *
   * **The rule turns on this**, and nothing in the roster moves when they
   * look away - so it is tracked, and the effect below re-runs on it rather
   * than waiting for the next read a parked page never makes. The rule is
   * `attention.ts`'s, shared with the frame probe so the two cannot drift.
   */
  let looking = $state(pageWatched());

  $effect(() => {
    looking = pageWatched();
    const stop = observeAttention((watching) => {
      looking = watching;
    });
    return () => stop?.();
  });

  /**
   * **A server run's take generations start again at 1.** Every take a
   * dictation stores carries the run id it was written under, so recording
   * the id this shell is on is what makes a restart's fresh generation 1
   * refuse to match a generation this browser kept: the value is compared at
   * the read, never wiped by a sweep.
   */
  $effect(() => {
    const wire = home.wire;
    if (wire !== null) rememberBoot(wire.boot_id);
  });

  /**
   * An ask that arrives while the person is not looking at its seat becomes a
   * notification.
   *
   * The page runs the rule on every client; the active platform delivers it.
   */
  $effect(() => {
    const wire = home.wire;
    if (wire === null) return;
    const notices = rising(asks, wire.boot_id, wire.agents, shownSeat(route), looking);
    for (const notice of notices) deliverAsk(notice);
    // **A decision wait is the second channel**, and a raise notifies with
    // no focus exemption - the app being frontmost does not mean the project
    // holding the wait is being looked at.
    const waits = waitsRising(asks, waitRows(wire));
    for (const notice of waits) deliverWait(notice);
  });

  /** A shell's notification click names its seat; the page owns the route. */
  $effect(() => {
    return platform().onNotificationRoute((route) => {
      routedByNotification = true;
      goTo(route);
    });
  });

  /**
   * A seat taken out from under the reader moves them off it.
   *
   * Two frames ask for it: the removal a cascade or a despawn lands
   * (`ThreadStatusChanged`), and the release announcement every close begins
   * with - the only word a viewer gets when the close was made in ANOTHER
   * view (#1930). The reader's own close lands them in `closeSeat`, and the
   * marks are forgotten as the roster catches up, so a project started again
   * is not suppressed by an old one.
   */
  $effect(() => {
    const open = connection;
    if (open === null) return;
    const land = (seat: SessionSlot, spawnedBy: SessionSlot | null): void => {
      // **The seat's session has ended, so its subscription goes with it.**
      // A visited seat is otherwise kept for the connection's life, and this
      // frame is one of the three doors that release it.
      releaseSeat(open, seat);
      // Both reads are untracked, so the effect subscribes once per
      // connection rather than once per roster read and route change.
      const wire = untrack(() => home.wire);
      if (wire === null) return;
      forgetClosed(wire);
      const showing = untrack(() => route);
      const onSeat =
        showing.name === 'session' &&
        subjectKey({ session: showing.slot }) === subjectKey({ session: seat });
      if (onSeat) go(removedLanding(wire, seat, spawnedBy));
    };
    const stopRemovals = watchRemovals(open, land);
    const stopReleases = watchReleases(open, (seat) => land(seat, null));
    return () => {
      stopRemovals();
      stopReleases();
    };
  });

  /**
   * How long the link has been open with nothing arriving, or `null`.
   *
   * **A healthy link is never quiet for this long.** The page's own probe is
   * answered every 15 s of quiet, and every inbound frame moves the stamp. A
   * number here means the link's own loop has stopped reporting - the
   * measured case is the 8 November server wedge, where the process stayed up
   * and the page heard nothing - and the page's own clock is the only thing
   * left that can say so.
   */
  const quietMs = $derived(
    connection === null
      ? null
      : silenceOf({
          status: connectionStatus,
          protocol: connection.serverProtocol(),
          heardAt,
          now: nowAt,
        }),
  );

  /**
   * The page has a read behind it and is no longer current.
   *
   * Both halves are needed: without the read the notice would sit above
   * "Reading the fleet..." claiming a last read that does not exist, and
   * without the staleness it would show while everything is fine. A link
   * nothing has arrived on is not current however open its status still says
   * it is.
   */
  const stale = $derived(
    connection !== null &&
      home.wire !== null &&
      !(connectionStatus === 'open' && settled && quietMs === null),
  );

  /** What it says: quiet, closed, or still trying. */
  const staleLine = $derived(
    quietMs !== null
      ? `No word from ${displayAddress(address)} for ${span(quietMs / 1_000)} - showing the last read`
      : connectionStatus === 'closed'
        ? `The connection to ${displayAddress(address)} was closed - showing the last read`
        : `Reconnecting to ${displayAddress(address)} - showing the last read`,
  );

  /**
   * The quiet line's stable sentence: the age is the only part that moves,
   * and a live region announces every change. The visible line keeps the
   * age; this is the version a screen reader hears, so the announcement
   * happens when the state changes rather than once a minute.
   */
  const quietSpoken = $derived(
    quietMs === null ? null : `No word from ${displayAddress(address)} - showing the last read`,
  );

  /**
   * The one line a protocol skew draws here, or `null` when this surface
   * draws none.
   *
   * The notice stands down on the door, which draws its own copy in its own
   * column rather than having a second identical strip stacked above it.
   */
  const skewLine = $derived(skew === null || route.name === 'connect' ? null : skewMessage(skew));

  /**
   * A settings frame this client could not read, said where the skew is.
   *
   * **The frame's failed state is drawn, not swallowed.** The shell's axes
   * keep the last applied sets on a frame it cannot read (the built-in sets
   * when none has landed), and without this line that is silent - the
   * person's configured mark, theme and font simply do not apply, with
   * nothing saying why.
   */
  const settingsFailedLine = $derived(
    $settingsFrame.status === 'failed' ? $settingsFrame.detail : null,
  );

  /**
   * The strip's line: a protocol skew first, then a settings frame this
   * client could not read. **A stale connection's own line comes before the
   * settings failure**: a dead link is the more urgent fact, and its branch
   * below would otherwise never draw. **And the door draws its own copy**,
   * as it does for the skew, so the strip stands down there rather than
   * stacking a second identical line above it.
   */
  const topLine = $derived(
    skewLine ?? (stale || route.name === 'connect' ? null : settingsFailedLine),
  );

  /**
   * Whether the session page is on screen to take the line: the route is a
   * seat's, and both the connection and the home read it draws with are
   * there. **A deep link before the home read lands, or after it was refused
   * or failed, leaves no Session mounted** - so the line must stay with the
   * strip rather than be handed to a page that will not draw it.
   */
  const sessionDrawn = $derived(
    route.name === 'session' && connection !== null && home.wire !== null,
  );

  /**
   * The same notice, for a drawn session page: it draws the line in its rail
   * footer - where the build facts live - rather than take the strip. The
   * strip is an in-flow row, and an in-flow row above a page declared
   * `100dvh` is a page that scrolls: the stray window scrollbar the maintainer saw over
   * the chat's own. The door's copy stands down the same way.
   */
  const sessionNotice = $derived(sessionDrawn ? (topLine ?? (stale ? staleLine : null)) : null);

  /** The same line with its age kept out of the announcement. */
  const sessionNoticeSpoken = $derived(
    !sessionDrawn || topLine !== null || !stale ? null : quietSpoken,
  );

  /** The notice the door draws for itself. */
  const doorNotice = $derived(skew === null ? settingsFailedLine : skewMessage(skew));

  function go(next: Route) {
    goTo(next);
  }

  /**
   * The connection the pages read through, and what it came with.
   *
   * Answers whether it was taken: a shell that has gone closes it instead, so
   * a submit that resolves after the unmount leaves no socket behind.
   */
  function take(connected: Extract<Attempt, { ok: true }>): boolean {
    if (destroyed) {
      connected.connection.close();
      return false;
    }
    // A second connect would otherwise leave the first socket open, still
    // subscribed to the home and still re-reading it, for the rest of the
    // session - and nothing would be drawing what it was keeping current.
    connection?.close();
    // **Every cached voice closes over the connection it was built on.** Kept
    // across a connect-elsewhere, a seat's voice would draw `listening` while
    // its frames and commands went to the socket that just closed.
    forgetVoices();
    // The axes come from the settings frame; the greeting's are the
    // pre-attach copy of the same values and would be a second writer.
    ownSettingsFrame(connected.connection.settingsOwner ?? connected.connection);
    settings = { ...DEFAULT_SETTINGS, dictate: connected.settings.dictate };
    // As the person wrote it rather than the socket URL: this is what a field
    // shows them if they come back to the door.
    address = connected.address;
    // **What the app opens on next time is the connection it KEPT**, and
    // "kept" is decided here: a launch that yields to a submit is closed
    // without reaching this function, so remembering at the attempt would
    // leave the app opening on the forge the person replaced.
    rememberAddress(connected.address);
    // **The parameter names where this tab IS, not where it was tried.** A
    // submit that corrects a stale `?server=` has moved the tab, so the URL
    // moves with it - otherwise the replaced parameter would outrank this
    // connection at the next launch and dial the dead address again.
    const search = movedParameter(location.search, connected.address);
    if (search !== null) history.replaceState(null, '', `${location.pathname}${search}`);
    connection = connected.connection;
    // **The browser follows the connection it draws through**: the page
    // drives the server's browser over this socket, on every client.
    installBrowser(connected.connection);
    // **The terminal follows the connection it draws through**: its attach,
    // its frames and its state pushes all ride this socket.
    stopTerminal?.();
    stopTerminal = installTerminalSurface(connected.connection);
    // **The web build's perf records ride this socket.** The shell writes its
    // own through `client_perf`; a page has no file, so the server holds it.
    setPerfSocket((records) => connected.connection.clientPerf?.(records) ?? false);
    // The reason belonged to the launch that produced it. Left standing, the
    // door a Back lands on accuses a forge that has just answered.
    failure = null;
    return true;
  }

  function connect(connected: Extract<Attempt, { ok: true }>) {
    if (!take(connected)) return;
    // **A share outranks the home here too.** A cold-start share lands on
    // `/share`, which draws the door when the launch could not connect; the
    // person's connect is what makes the sheet drawable, and moving them home
    // would hide the files they shared behind a Back.
    if (get(pendingShare) !== null) {
      // The door was drawn on `/share` itself, so a push would put a second
      // entry of the same page behind the reader.
      if (get(currentRoute).name !== 'share') go({ name: 'share' });
      return;
    }
    go({ name: 'home' });
  }

  /**
   * Follow a link in place.
   *
   * Every page draws real `<a href>` elements, so a link works with the
   * keyboard, opens in a new tab on a modifier, and reads as a link to
   * assistive tech. This keeps an unmodified click inside the app instead of
   * reloading it, which is the one thing a real anchor does that an SPA does
   * not want.
   */
  function follow(event: MouseEvent) {
    if (event.defaultPrevented || event.button !== 0) return;
    if (event.metaKey || event.ctrlKey || event.shiftKey || event.altKey) return;
    const target = event.target;
    if (!(target instanceof Element)) return;
    const anchor = target.closest('a[href]');
    if (!anchor || anchor.getAttribute('target') === '_blank') return;
    const href = anchor.getAttribute('href');
    if (!href || !href.startsWith('/')) return;
    event.preventDefault();
    const next = parseRoute(href);
    // **The click's own mark (#2513).** Taken at the handler that takes the
    // click, before the route moves: the gap a switch pays has two halves,
    // and this is where the first one starts.
    if (next.name === 'session') noteSeatClick(next.slot);
    go(next);
  }
</script>

<!--
  The listener goes on the body rather than on a wrapper element, because the
  sheet already owns `.session-page`: it is the session page's three-column grid, and a
  same-named wrapper here would hand the shell the session's columns.
-->
<svelte:body onclick={follow} />

<!-- Once per page: a `<use>` reference resolves against the document it is in. -->
<Sprite />

{#if booting}
  <!-- A landmark, so the one thing on screen sits inside one like every page. -->
  <main class="wrap">
    <p class="opening">Opening {displayAddress(address)}...</p>
  </main>
{:else}
  {#if topLine && sessionNotice === null}
    <!-- A status, because the page behind it is live: the notice reads the
         two stamps, it does not stop anything. -->
    <p class="stale" role="status">{topLine}</p>
  {:else if stale && sessionNotice === null}
    <!-- A live region rather than a landmark: the pages below each carry the
         page's own `main`, and a second one would be a second page. **The age
         is aria-hidden**: it moves every minute, and announcing it each time
         is the noise this keeps out. -->
    <p class="stale" role="status">
      {#if quietSpoken === null}
        {staleLine}
      {:else}
        <span aria-hidden="true">{staleLine}</span><span class="sr">{quietSpoken}</span>
      {/if}
    </p>
  {/if}

  <Router
    {route}
    {settings}
    {address}
    {home}
    {failure}
    {connection}
    notice={doorNotice}
    {sessionNotice}
    {sessionNoticeSpoken}
    connected={connection !== null}
    onconnect={connect}
  />
{/if}

<style>
  .opening {
    color: var(--muted);
    font-size: var(--fs-base);
    margin-top: 12vh;
    text-align: center;
  }

  /* `--s2` rather than a wash of its own: the token set is closed, and a
     notice is a raised surface. */
  .stale {
    background: var(--s2);
    color: var(--text);
    font-size: var(--fs-label);
    padding: 6px 12px;
    text-align: center;
  }
</style>
