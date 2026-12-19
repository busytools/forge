<script lang="ts">
  import Icon from '../components/Icon.svelte';
  import { tabRows, whyText, type TabRow } from '../browser/host';
  import { canAttach, listTabs, onConnection, onTabs } from '../browser/link';
  import { openSurface, rememberedRow } from '../browser/surface.svelte';
  import type { BrowserTabList } from '../protocol';
  import type { SessionSlot } from '../wire/types';

  /**
   * The browser badge in the strip above the composer: the slot's own tab and
   * what it is doing, with **show**, and **start** on a slot whose browser has
   * not opened yet.
   *
   * **The badge is the person's door even when no tab exists**, the terminal
   * row's rule: a slot whose agent never used the browser must not leave the
   * person with no way in, so the badge is always drawn and its button opens
   * the slot's browser. **The badge is only a door**: the takeover covers and
   * inerts the row while it is up, so nothing here hides it, and a click
   * always opens. It opens the page the surface last showed when the listing
   * still carries it - so a person window that followed the surface in is not
   * stranded once the takeover is lowered - and the slot's own tab otherwise.
   * **One slot, one tab**: the tab tools drive a single tab per seat, so the
   * badge reads that tab and nothing else - another seat's tab and the
   * person's own windows are never this row's state.
   */
  let { slot = null }: { slot?: SessionSlot | null } = $props();

  /** Whether this page can show the server's browser at all. */
  const capable = canAttach();

  /** The last list the browser link answered, and the rows it drew. */
  let listing = $state<BrowserTabList | null>(null);
  let rows = $state<TabRow[]>([]);

  /**
   * **How the tab read stands, and it is drawn.** An unanswered read is not
   * evidence that the slot has no tab, so the badge says "reading" rather
   * than "off"; a refused read says it could not be read. Both leave the door
   * live, because the click still has a browser to open.
   */
  let read = $state<'loading' | 'ready' | 'failed'>('loading');
  /** The refusal's own sentence when the read was refused. */
  let why = $state<string | null>(null);

  /** The clock the idle line reads: a minute's tick is all "closing in Nm" needs. */
  let now = $state(Date.now());

  $effect(() => {
    const timer = setInterval(() => {
      now = Date.now();
    }, 30_000);
    return () => clearInterval(timer);
  });

  /** The slot's owner line, as a tab row spells it. */
  const owner = $derived(slot === null ? null : `${slot.org}/${slot.project}/${slot.label}`);

  /**
   * **The slot's own tab, and only it**: a person's window and another seat's
   * tab are not rows the badge reads, so they are not drawn or counted here.
   */
  const row = $derived(
    owner === null ? undefined : rows.find((entry) => entry.owner === owner && !entry.person),
  );

  /** How the profile's connection reads in one line. */
  const connectedText = $derived(
    listing === null
      ? 'reading'
      : listing.up
        ? listing.connected
          ? 'connected'
          : 'the host is up, no driver attached'
        : 'no host up',
  );

  /** When the idle clock closes the profile, in the row's own words. */
  const closingText = $derived.by((): string | null => {
    const at = listing?.closing_at_ms;
    if (at === null || at === undefined) return null;
    const minutes = Math.max(0, Math.ceil((at - now) / 60_000));
    return minutes === 0 ? 'closing now' : `closing in ${minutes}m`;
  });

  /** The hover: whose profile this is, and how it stands. */
  const hover = $derived(
    listing === null
      ? "the server's browser"
      : `${listing.profile} · ${connectedText}${closingText === null ? '' : ` · ${closingText}`}`,
  );

  /** The button's title: the refusal's sentence when the read was refused. */
  const title = $derived(read === 'failed' && why !== null ? why : hover);

  /** What the slot's tab is doing, in words rather than only a colour. */
  const stateText = $derived.by((): string => {
    if (read === 'loading') return 'reading';
    if (read === 'failed') return 'the browser could not be read';
    const held = row;
    if (held === undefined) return 'off';
    if (held.dialog !== null) return 'a dialog is waiting';
    if (held.state === 'held') return 'waiting for you';
    if (held.state === 'in_use') return 'in use';
    if (held.state === 'idle') return 'idle';
    // **A state this page has no vocabulary for is drawn as itself**, never
    // as an idle tab.
    return held.state;
  });

  /** Whether the badge is the plain start door: a read listing with no slot tab. */
  const startDoor = $derived(read === 'ready' && row === undefined);

  /** The go word and the accessible name both follow the state. */
  const goText = $derived(startDoor ? 'start' : 'show');
  const label = $derived(startDoor ? 'start the browser' : `show the browser, ${stateText}`);

  /** The tab's mark: the ring for a call in use, the warn dot for a wait,
   *  the cross for a read that was refused, and the idle disc otherwise. */
  const mark = $derived(
    read === 'failed'
      ? 'bad'
      : read === 'loading' || row === undefined
        ? 'idle'
        : row.dialog !== null || row.state === 'held'
          ? 'warn'
          : row.state === 'in_use'
            ? 'ring'
            : 'idle',
  );

  /** What the mark says on hover. */
  const markHover = $derived.by((): string => {
    if (read === 'loading') return 'the browser is being read';
    if (read === 'failed') return 'the browser could not be read';
    const held = row;
    if (held === undefined) return 'the browser is not started';
    if (held.dialog !== null) return 'a page dialog is holding this tab';
    if (held.state === 'held') return 'a hand-off is waiting here';
    if (held.state === 'in_use') return 'this tab is in use';
    if (held.state === 'idle') return 'this tab is idle';
    return `the server says this tab is ${held.state}`;
  });

  /** One list into the badge. **A list this page cannot read is a failed
   *  read**, drawn as itself rather than left as a healthy stale claim. */
  function absorb(list: BrowserTabList): void {
    try {
      rows = tabRows(list);
    } catch (error) {
      const reason = whyText(error);
      console.warn(`the browser's tabs could not be read: ${reason}`);
      read = 'failed';
      why = reason;
      return;
    }
    listing = list;
    read = 'ready';
    why = null;
  }

  /**
   * What each read was issued as, so a read that lands after a newer one
   * cannot write over what came later.
   */
  let readToken = 0;

  /** The slot's tabs, read at mount and after every open or close. */
  async function readTabs(): Promise<void> {
    const token = (readToken += 1);
    try {
      const list = await listTabs(slot);
      if (token !== readToken) return;
      absorb(list);
    } catch (error) {
      if (token !== readToken) return;
      const reason = whyText(error);
      console.warn(`the browser's tabs could not be read: ${reason}`);
      read = 'failed';
      why = reason;
    }
  }

  $effect(() => {
    void readTabs();
  });

  // **The ask subscribes the connection; the push follows it.** The server
  // pushes every change as `browser_tabs`, so the badge never polls.
  $effect(() => {
    let stop: (() => void) | null = null;
    let live = true;
    void onTabs((list) => {
      if (!live) return;
      // **A push answers the read.** It is newer than any read still in
      // flight, so the token moves before the list is absorbed and an older
      // read cannot flip the badge back to what it saw before the push.
      readToken += 1;
      absorb(list);
    }).then((off) => {
      if (live) stop = off;
      else off();
    });
    return () => {
      live = false;
      stop?.();
    };
  });

  /**
   * **A reconnect re-reads the tabs.** The push subscription lived on the
   * socket that dropped; without a read the badge froze on its last list
   * while a fresh connection pushed nothing.
   */
  $effect(() => {
    let stop: (() => void) | null = null;
    let live = true;
    void onConnection(() => {
      if (live) void readTabs();
    }).then((off) => {
      if (live) stop = off;
      else off();
    });
    return () => {
      live = false;
      stop?.();
    };
  });

  /**
   * The takeover moving - the hardware Back on the phone, or a raise - says
   * nothing in THIS page acted, so every word re-reads the row.
   */
  $effect(() => {
    const onTakeover = (event: Event): void => {
      const what = (event as CustomEvent<string>).detail;
      if (what !== 'lowered' && what !== 'done' && what !== 'raised') return;
      void readTabs();
    };
    window.addEventListener('forge-takeover', onTakeover);
    return () => window.removeEventListener('forge-takeover', onTakeover);
  });

  /**
   * Open the browser: the page the surface last showed when this listing
   * still carries it, else the slot's own tab. **The door is live whatever
   * the read says** - a read that has not answered, or was refused, still
   * has a browser to open.
   */
  async function toggle(): Promise<void> {
    const remembered = slot === null ? null : rememberedRow(slot);
    // **The number and the kind, never the title or the opener**: the
    // remembered page may be a person window under the slot's tab, and a
    // number alone would open whatever now stands in its place. The title
    // changes as a page loads and the opener is rewritten when the tab that
    // opened a window closes, so matching either would strand a window that
    // is still open.
    const match =
      remembered === null || listing === null
        ? undefined
        : listing.rows.find(
            (entry) => entry.number === remembered.number && entry.person === remembered.person,
          );
    const whyOpen = await openSurface(listing?.profile ?? null, slot, match?.number ?? null);
    if (whyOpen !== null) {
      console.warn(`the browser did not open: ${whyOpen}`);
    }
    await readTabs();
  }
</script>

{#if !capable}
  <span class="bz-note">
    <Icon name="web" />
    browser
    <span class="tx">this page cannot show the browser</span>
  </span>
{:else}
  <button type="button" class="bz-tog" aria-label={label} {title} onclick={toggle}>
    <Icon name="web" />
    {#if mark === 'ring'}
      <span class="ring" title={markHover}></span>
    {:else if mark === 'warn'}
      <span class="dot warn" title={markHover}></span>
    {:else if mark === 'bad'}
      <Icon name="x" class="bad" />
    {:else}
      <span class="dot idle" title={markHover}></span>
    {/if}
    browser
    <span class="tx">{stateText}</span>
    <span class="go">{goText}</span>
  </button>
{/if}

<style>
  /* The terminal pill's dress: one borderless pill, glyph, state mark, word,
     state and door - never a bordered chip with a second bordered button
     inside it. */
  .bz-tog {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 3px 8px;
    border: 1px solid transparent;
    border-radius: 999px;
    background: none;
    color: var(--dim);
    font: inherit;
    white-space: nowrap;
    cursor: pointer;
  }
  .bz-tog:hover,
  .bz-tog:focus-visible {
    background: var(--s3);
    color: var(--text);
  }
  .bz-note {
    display: flex;
    align-items: center;
    gap: 6px;
    padding: 3px 8px;
    color: var(--dim);
    font: inherit;
    white-space: nowrap;
  }
  .tx {
    color: var(--dim);
  }
  .go {
    color: var(--muted);
  }
  .bz-tog:hover .go,
  .bz-tog:focus-visible .go {
    color: var(--text);
  }
  .ring {
    width: 8px;
    height: 8px;
    border: 2px solid var(--accent);
    border-radius: 50%;
  }
  @media (pointer: coarse) {
    .bz-tog {
      min-height: 44px;
    }
  }
</style>
