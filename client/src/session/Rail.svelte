<script lang="ts">
  import type { Readable } from 'svelte/store';
  import Icon from '../components/Icon.svelte';
  import AttentionMark from '../home/AttentionMark.svelte';
  import Age from './Age.svelte';
  import { hrefForSlot } from '../routes';
  import type { Connection } from '../socket';
  import type { BoardWire } from '../wire/board';
  import type { HomeWire } from '../wire/home';
  import type { SessionSlot } from '../wire/types';
  import CloseChip from './CloseChip.svelte';
  import { closeSeat, closingSeat } from './close';
  import type { RailMode } from './rail-mode';
  import GroupFold from '../components/GroupFold.svelte';
  import SleeperFold from './SleeperFold.svelte';
  import {
    engineLabel,
    failedLine,
    fleetCount,
    pendingLine,
    railFooter,
    railGroups,
    railMark,
    rowMark,
    type RailProject,
  } from './view';

  /**
   * The projects rail: every declared project, grouped by the strongest state
   * among its own rows, with its threads under it.
   *
   * The rows are the home's, so a seat reads the same here as it does one
   * click away. What the rail adds is the grouping and the reason line.
   */
  let {
    home,
    board = null,
    current,
    now,
    connection,
    notice = null,
    noticeSpoken = null,
    engine = null,
    mode = 'static',
    onpin = null,
    onenter = null,
    onleave = null,
  }: {
    home: HomeWire;
    /** The board's read, for each row's task cell (#2517). Absent while it
     *  is still landing, which draws the rows without one. */
    board?: BoardWire | null;
    /** The seat the page is showing, which is the one row the rail marks. */
    current: SessionSlot;
    now: Readable<number>;
    /** What a row's close chip acts through, and what moves the reader after it. */
    connection: Connection;
    /** The non-default engine the seat's last launch resolved, off the
     *  session record's header - `cli`, and `null` for the built-in `forge`
     *  engine or while the seat holds no session record, which draws no
     *  stamp rather than guessing. */
    engine?: string | null;
    /** The connection's own line - a protocol skew or a reconnect - drawn
     *  over the versions, where the build facts live. */
    notice?: string | null;
    /**
     * The same line with its moving age left out: the visible line keeps
     * the age, and the live region announces only the stable sentence.
     * `null` when the line has nothing that moves, and it draws plainly.
     */
    noticeSpoken?: string | null;
    /** The rail's presence, which the pin's own word follows. */
    mode?: RailMode;
    /** Flips the column and the peek: pinned open, or floating on hover.
     *  Absent, the pin is not drawn - a harness that reads the list alone. */
    onpin?: (() => void) | null;
    /** The pointer arriving here holds a hover-summoned peek open. */
    onenter?: (() => void) | null;
    /** And leaving arms its close, the chip's own grace again. */
    onleave?: (() => void) | null;
  } = $props();

  const groups = $derived(railGroups(home, board, current, closingSeat));
  /**
   * The account, the builds and the engine stamp, which sit under the list
   * rather than in it: the projects scroll behind them.
   */
  const foot = $derived(railFooter(home, current, connection.serverProtocol(), $now, engine));

  /**
   * Close one row's seat. The command the row sends and where the reader
   * lands are `session/close.ts`'s, which knows the two gestures of the view
   * this client replaced apart.
   */
  function close(slot: SessionSlot): void {
    closeSeat(connection, home, slot, current);
  }
</script>

<!--
  Named, because the page carries two `aside` elements: two complementary
  landmarks with the same implicit name are one landmark to a screen reader,
  and neither can be navigated to by name.
-->
<aside
  class="rail left"
  aria-label="projects"
  onpointerenter={(event) => {
    if (event.pointerType === 'mouse') onenter?.();
  }}
  onpointerleave={(event) => {
    if (event.pointerType === 'mouse') onleave?.();
  }}
>
  <div class="banner">
    <span class="t">projects</span>
    <span class="n ml">{fleetCount(home)}</span>
    <!-- The pin says where the rail is next: pinned open is the column,
         floating is the hover-summoned peek. There is no close - the rail
         is always one of the two, and the overlay closes by Esc, a click
         outside or Back. -->
    {#if onpin !== null}
      <button
        class="pin"
        type="button"
        title={mode === 'static' ? 'float the rail on hover' : 'pin the rail open'}
        aria-label={mode === 'static' ? 'float the rail on hover' : 'pin the rail open'}
        onclick={onpin}
      >
        <Icon name={mode === 'static' ? 'out' : 'in'} />
      </button>
    {/if}
  </div>
  <div class="scroll">
    <!-- One project's block, drawn the same in a folded group and an open
         one: the asleep heading is the only thing a folded group changes. -->
    {#snippet projectBlock(project: RailProject)}
      {@const orchestratorDot = rowMark(project.row, closingSeat)}
      <!-- A row this client has just closed reads asleep AT ONCE, and its dot
           pulses while the core finishes: the seat leaves the reader's
           working section on the click rather than sitting there for the
           seconds the shutdown takes (#1712). -->
      <div class="pj">
        <div class="pr" class:on={project.shown === 'orchestrator'}>
          <span class="dot-slot"><span class="dot {orchestratorDot}"></span></span>
          <span class="nm"
            ><a class="rail-go" href={hrefForSlot(project.row.slot)}>{project.name}</a></span
          >
          <!-- The non-default engine the seat's last launch resolved, marked
               only when the server states one: a built-in row is exactly the
               row it drew before the mark existed, and a seat holding no
               record draws nothing rather than guessing from its project. -->
          {#if project.row.engine !== null}
            <span class="eng" title={`the ${engineLabel(project.row.engine)} engine`}
              >{engineLabel(project.row.engine)}</span
            >
          {/if}
          <span class="org">{project.org}</span>
          <AttentionMark waits={project.waits} org={project.org} project={project.name} {now} />
          {#if project.asleep}
            <Age at={project.age} {now} />
          {:else}
            <CloseChip name={project.name} onclose={() => close(project.row.slot)} />
          {/if}
        </div>
        {#if project.why !== null}
          <div class="why" class:bad={project.why.bad}>{project.why.line}</div>
        {/if}
        {#each project.threads as thread (thread.slot.label)}
          {@const failed = failedLine(thread)}
          {@const pending = pendingLine(thread)}
          <div class="wk" class:on={project.shown === thread.slot.label}>
            <!-- No closing arm here: a closed thread folds into the sleeper
                 fold on the grouping, so this each never draws one. -->
            <span class="dot {railMark(thread.state)}"></span>
            <span class="nm"
              ><a class="rail-go" href={hrefForSlot(thread.slot)}>{thread.slot.label}</a></span
            >
            <!-- The thread's own engine, marked on the same rule as its
                 project's row: a thread launched on the CLI carries the
                 chip, a built-in one and an unstarted seat carry none. -->
            {#if thread.engine !== null}
              <span class="eng" title={`the ${engineLabel(thread.engine)} engine`}
                >{engineLabel(thread.engine)}</span
              >
            {/if}
            <AttentionMark waits={thread.waits} org={project.org} project={project.name} {now} />
            <CloseChip name={thread.slot.label} onclose={() => close(thread.slot)} />
          </div>
          <!-- The ask and the failure both draw under the row they belong
               to, dim the way the view this client replaced drew its sub-row:
               the row's own mark carries the colour, and on the project's
               line the words would read as the orchestrator's. They are
               independent - the ask leads, the failure follows - so a failing
               thread keeps both its ask and the reason it failed, and a heal
               keeps its attempt count. -->
          {#if pending !== null}
            <div class="why">{pending}</div>
          {/if}
          {#if failed !== null}
            <div class="why">{failed}</div>
          {/if}
          <!-- The tree a thread runs in, hung under the thread's own name:
               the path alone, a little under the sub-row's size, and on
               hover it slides left to show whatever the row was too narrow
               for. -->
          {#if thread.tree !== null}
            <div class="why where" title={thread.tree}><span>{thread.tree}</span></div>
          {/if}
        {/each}
        <!-- The seats this project has asleep, behind one row that counts
             them: they are rows a reader is not working in, and the count is
             what keeps the fold from reading as a project with no threads. -->
        {#if project.sleeping.length > 0}
          <SleeperFold sleeping={project.sleeping} shown={project.shown} closing={closingSeat} />
        {/if}
      </div>
    {/snippet}

    {#each groups as group (group.heading)}
      {#if group.hidden === null}
        <div class={group.klass}>{group.heading}</div>
        {#each group.projects as project (project.org + '/' + project.name)}
          {@render projectBlock(project)}
        {/each}
      {:else}
        <GroupFold
          heading={group.heading}
          count={group.hidden}
          mark={group.mark}
          holds={group.holds}
        >
          {#each group.projects as project (project.org + '/' + project.name)}
            {@render projectBlock(project)}
          {/each}
        </GroupFold>
      {/if}
    {/each}
  </div>

  <!-- The rail's own footer: below the list, so the projects scroll behind it
       rather than with it. Its class is its own - `.foot` is the composer's
       key-hint line, and a second `.foot` would take that rule's mono and its
       size with it. -->
  <div class="rfoot">
    {#if notice !== null}
      <div class="notice" role="status">
        {#if noticeSpoken === null}
          {notice}
        {:else}
          <!-- The age moves every minute, and it is aria-hidden so the live
               region announces the state rather than the clock. -->
          <span aria-hidden="true">{notice}</span><span class="sr">{noticeSpoken}</span>
        {/if}
      </div>
    {/if}
    <div class="who">
      <span class="led {foot.account.tone}"></span>
      <span class="an">{foot.account.name}</span>
      {#if foot.account.state !== null}<span class="st">{foot.account.state}</span>{/if}
    </div>
    {#if foot.figures.length > 0}
      <div class="frs">
        {#each foot.figures as figure (figure.label)}
          <div class="fr">
            <span class="k">{figure.label}</span>
            <span class="v" class:none={figure.dim}>{figure.value}</span>
          </div>
        {/each}
      </div>
    {/if}
    {#if foot.windows.length > 0}
      <div class="frs">
        {#each foot.windows as window (window.label)}
          <!-- Two lines per window: the rail is too narrow for the label,
               bar, percent, mark and reset on one line. The mark's slot is
               reserved on every row so the percents line up whether or not
               a window is spent. -->
          <div class="win">
            <div class="bar">
              <span class="lb">{window.label}</span>
              <span class="tk"><span class="fl" style={`width:${window.percent}%`}></span></span>
              <span class="pc" class:none={window.dim}>{window.text}</span>
              <span class="lim">{window.atLimit ? 'at limit' : ''}</span>
            </div>
            {#if window.reset !== ''}<span class="eta">{window.reset}</span>{/if}
          </div>
        {/each}
      </div>
    {/if}
    <div class="vers">
      <!-- The pair, both sides stated: a mismatch is then a difference the
           reader sees here, with the notice above naming what to run. -->
      <div class="v" class:skewed={foot.versions.skewed}>
        <span class="vt">server {`v${foot.versions.serverForge}`}</span>
        <span class="vs">{`\u{b7} socket v${foot.versions.serverProtocol ?? '\u{2014}'}`}</span>
      </div>
      <div class="v" class:skewed={foot.versions.skewed}>
        <span class="vt">client {`v${foot.versions.clientForge}`}</span>
        <span class="vs">{`\u{b7} socket v${foot.versions.clientProtocol}`}</span>
      </div>
      <!-- The non-default engine the seat's last launch resolved, drawn by
           its own name beside the builds it binds. Nothing is drawn for the
           built-in engine or while the seat holds no session record, so
           neither reads as a stamp. -->
      {#if foot.versions.engine !== null}
        <div class="v">engine {engineLabel(foot.versions.engine)}</div>
      {/if}
      {#if foot.versions.claude !== null}
        <div class="v">
          <!-- The space between the version and the arrow is part of the row,
               not something the two nodes happen to be laid out with: written
               as a space at all it survives, and omitted it is the run-together
               pair the row drew before. The line names the CLI's own version:
               the seat's engine may be the port, and the footer has no row
               for that binary's version. -->
          claude CLI v{foot.versions.claude}
          {#if foot.versions.update !== null}<span class="up"
              >{'\u{2192}'} v{foot.versions.update}</span
            >{/if}
        </div>
      {/if}
    </div>
  </div>
</aside>
