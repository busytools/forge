<script lang="ts">
  import { untrack } from 'svelte';

  import Chevron from '../components/Chevron.svelte';
  import Icon from '../components/Icon.svelte';
  import Ansi from './Ansi.svelte';
  import BashDiff from './BashDiff.svelte';
  import { bashDiffFigure } from './bash-diff';
  import Code from './Code.svelte';
  import Decision from './Decision.svelte';
  import DiffCode from './DiffCode.svelte';
  import Forge from './Forge.svelte';
  import Call from './Call.svelte';
  import Hooks from './Hooks.svelte';
  import MarkdownDiff from './MarkdownDiff.svelte';
  import MarkdownPanel from './MarkdownPanel.svelte';
  import Notice from './Notice.svelte';
  import { forgeToolName, iconOf, isBrowserTool, isEdit, mcpParts } from './families';
  import { omittedText, opensByDefault, type CallBody, type ToolLeaf } from './leaves';
  import { formatOf } from '../format/policy';
  import { hasDefinitionChange, patchLines } from '../format/markdown-diff';
  import { duration, tokens } from './numbers';
  import { outputs } from './outputs.svelte';
  import Prose from './Prose.svelte';
  import { firstLine, searchHits, stripEscapes, withoutLineNumbers } from './text';
  import Thought from './Thought.svelte';
  import { subagents } from './subagents.svelte';
  import type { DispatchAccess } from './dispatches.svelte';
  import { dispatchFrames } from './timeline';

  /**
   * One call: what it was, whether it came back, and what it came back with.
   *
   * The group above keys this row by the row's own key, which for a call is
   * the id the wire gave it. A place in the list is not a key: a page landing
   * with its copy of the turn can put a block above this row, and every place
   * below it shifts - which remounts the row and closes what the reader had
   * open in it.
   *
   * `open` is what the row's own kind decides - a mutation's diff, or a Bash
   * call's edit diff, is drawn without being asked while it is small enough
   * to draw, and a Bash call's edit diff opens under the same bound over its
   * whole drawn body: command output rows and the diff's rows count
   * together, so a small diff beside a huge output starts closed - and the
   * reader's own toggling takes it from there.
   */
  let {
    call,
    open = false,
    k,
    dispatch = null,
    vaultAskPending = true,
    onreadoutput = null,
    onwatchoutput = null,
  }: {
    call: ToolLeaf;
    open?: boolean;
    /**
     * The column's dispatch binding: the open row's own transcript read,
     * watch and drop, over the connection the column holds.
     *
     * `null` for a row drawn without a column (a fixture, another view): it
     * draws no dispatch body and asks nothing, the same way a backgrounded
     * row without a column invents no output ask.
     */
    dispatch?: DispatchAccess | null;
    /**
     * Whether the seat holds a vault ask, which decides an in-flight vault
     * call's waiting-versus-running chip, dispatching calls included.
     */
    vaultAskPending?: boolean;
    /**
     * The way the row asks for a backgrounded call's own output when it
     * settles, handed down by the column - which holds the connection the
     * ask goes over.
     *
     * `null` for a row that is not in a column: the ask is a wire round trip
     * and a row drawn without one (a fixture, another view) draws the ack it
     * already has rather than inventing an ask nobody hears.
     *
     * `final` marks the one ask made when the call settles, which supersedes
     * a read the column still has outstanding.
     */
    onreadoutput?: ((callId: string, final?: boolean) => void) | null;
    /**
     * The way the row watches a backgrounded call's output while it runs,
     * handed down by the column, which holds the connection the watch lives
     * on. `true` starts the watch and `false` stops it; the server pushes the
     * tail while the watch is held.
     */
    onwatchoutput?: ((callId: string, watch: boolean) => void) | null;
    /**
     * The fold's own name for this row, which the row draws in `data-k`.
     *
     * **Required, and the wire id would not do**: an id-less `tool_use` leaves
     * it empty, and two such rows would carry one key. The leaves list hands
     * the fold's key down.
     *
     * **The column's anchor does not look this far down today**: its scan
     * takes the first row whose box crosses the viewport's top, and the unit
     * row enclosing this one always comes first in document order - so this
     * key is for a finer hold than the unit's, not the one in force, and
     * nothing is spent on it while the scan stops at the unit.
     */
    k: string;
  } = $props();

  /**
   * Whether the row is open, held HERE rather than drawn from the prop.
   *
   * The prop says where the row starts - a mutation's diff, or a Bash call's
   * edit diff, is open without being asked while its whole drawn body is
   * small enough to draw, the command output rows and the diff's rows counted
   * together, so a small diff beside a huge output starts closed - and the
   * element owns the state from then on: a row is re-rendered
   * whenever the turn is, and an `open` attribute written from a prop on
   * every update closes a row the reader has just opened.
   *
   * **A late opener is the one exception, and only its edge.** A decision's
   * block arrives with the result, after the row has mounted closed, so a
   * snapshot alone would draw the live and re-read paths differently; the row
   * opens on the false -> true edge of the prop and never again. The reader's
   * close wins only once that edge has fired: before it, a late opener (a
   * decision block, or a Bash call's edit diff arriving with the result) opens
   * the row once, even when the reader opened and collapsed it while it was
   * pending. That is the decision block's own rule, kept so the live and
   * re-read paths draw alike. An edit's diff is in the call at mount, so the
   * edge only ever fires for content that arrived late.
   */
  let opened = $state(untrack(() => open));
  /** The provider block's raw control is closed until asked, like the notice's. */
  let provRaw = $state(false);

  $effect(() => {
    if (open && !untrack(() => opened)) opened = true;
  });

  /** The tools whose body is a list of hits rather than prose or a command's output. */
  const SEARCHES = new Set(['Grep', 'Glob', 'LS']);

  /** The hits a search call came back with, or `null` when this is not one. */
  const hits = $derived(
    // A failed search carries no hits: its reason must draw through the
    // pieces, not be swallowed by a hits path that has nothing to list.
    SEARCHES.has(call.name) && !call.body.some((piece) => piece.kind === 'error')
      ? searchHits(
          // A hit is a location and a line of text, and the escapes a body
          // keeps for the terminal box are not part of either - left on, a
          // coloured Grep line stops reading as a hit at all.
          stripEscapes(
            call.body.map((piece) => (piece.kind === 'text' ? piece.text : '')).join('\n'),
          ),
        )
      : null,
  );

  /**
   * What a Read's file is, decided by the one per-format policy.
   *
   * The bytes are the result's own text, so a filename table and a shebang
   * are read the same way the Files reader reads them.
   */
  const readFormat = $derived.by(() => {
    if (call.name !== 'Read') return null;
    const text = call.body.find(
      (piece): piece is Extract<CallBody, { kind: 'text' }> => piece.kind === 'text',
    );
    // The CLI writes a gutter on every line; the file is what is after it,
    // and a shebang has to be read from the file's own first line.
    const file = text === undefined ? null : withoutLineNumbers(stripEscapes(text.text));
    return formatOf(call.title, file === null ? null : new TextEncoder().encode(file));
  });

  /**
   * Whether a read's body is a file the code panel draws: code or text.
   *
   * **Only those two.** An image or PDF result's sidecar ("Saved to ...") is
   * text about the call, not the file, and used to draw in the terminal box;
   * sending it to the code panel invented a plain-text note for a file that
   * was never read as text.
   */
  function asCode(piece: CallBody): boolean {
    return piece.kind === 'text' && (readFormat?.kind === 'code' || readFormat?.kind === 'text');
  }

  /**
   * Whether this call's failed body is a command's own output, which the
   * terminal box draws and prose must not.
   *
   * **The forge terminal's `run` only, and only when it answered like one** -
   * `Exit code N` leading the text. Another server's tool, or a run refused
   * before it started (a parked hand-off, a shell that would not spawn), may
   * carry a `command` in its input while its failure text is a sentence, and
   * those keep the prose lane. The row is asked rather than the field, so a
   * third-party MCP server's rendering cannot change here.
   */
  const commandOutput = $derived.by(() => {
    if (call.row.kind !== 'forge' || call.row.family !== 'terminal') return false;
    if (forgeToolName(call.name) !== 'terminal__run') return false;
    const text = call.body.find(
      (piece): piece is Extract<CallBody, { kind: 'text' }> => piece.kind === 'text',
    );
    return text !== undefined && text.text.startsWith('Exit code ');
  });

  /**
   * The grammar the panel draws with, from the format the row detected.
   *
   * Handed down rather than re-derived: the panel's text still carries the
   * CLI's `N<TAB>` gutter, and a shebang cannot be read through it.
   */
  const readLanguage = $derived(readFormat?.kind === 'code' ? readFormat.language : null);

  /** A piece the patch box does not draw: a run of text, or a picture. */
  type RunPiece = Exclude<CallBody, { kind: 'diff' } | { kind: 'hunk' }>;

  /**
   * The words a piece draws with.
   *
   * Every branch below the image and error arms draws a text piece - the arms
   * above them take the rest - so this is the narrowing the template needs to
   * hand a string on, rather than a cast that would hide a piece arriving in a
   * shape no arm claims. **The other kinds answer their own words rather than
   * a blank**: unreachable today, but a piece no arm claimed must draw as
   * itself rather than as nothing (rule 25).
   */
  function textOf(piece: RunPiece): string {
    if (piece.kind === 'text') return piece.text;
    if (piece.kind === 'error') return piece.message;
    if (piece.kind === 'omitted') return omittedText(piece.bytes);
    if (piece.kind === 'tools') {
      const note = toolNote(piece.note);
      const lines = [
        ...(piece.query === '' ? [] : [`query  ${piece.query}`]),
        ...piece.loaded.map((tool) => `${tool.short} \u{b7} ${tool.wire}`),
        ...(note === null ? [] : [note]),
      ];
      return lines.length === 0 ? 'ToolSearch' : lines.join('\n');
    }
    // Truthy rather than non-null, matching the image arm's own drawing: a
    // mime the wire sent as an empty string draws no separator after it.
    return piece.mime ? `image \u{b7} ${piece.mime}` : 'image';
  }

  /** The note a tool-search body draws, escapes stripped, or null when it draws nothing. */
  function toolNote(note: string | null): string | null {
    if (note === null) return null;
    const text = stripEscapes(note);
    return text.trim() === '' ? null : text;
  }

  /**
   * Which box a backgrounded call's notice goes at the end of: the last one
   * the call's result drew, which is where the drawing puts it.
   *
   * `-1` when the body drew no line at all, which is a result carrying only an
   * image - the notice is drawn in a box of its own there, because a line with
   * nowhere to sit is a line dropped.
   */
  const rest = $derived(
    call.body.filter((piece) => piece.kind !== 'diff' && piece.kind !== 'hunk'),
  );

  /**
   * The diff and hunk pieces, which draw inside ONE box.
   *
   * **Several hunks are several parts of one change**, and a box each made them
   * read as unrelated cards: two filled headers with nothing between them, on a
   * row whose title already names the file both of them are in. One box, and a
   * hairline carrying each hunk's range is the whole of what separates them.
   */
  const patches = $derived(
    call.body.filter((piece) => piece.kind === 'diff' || piece.kind === 'hunk'),
  );

  /** The Bash call's edit diff, when its record carried one. */
  const bashDiff = $derived(call.bashDiff ?? null);

  /** The row's file-count summary figure for a drawable Bash diff, or null. */
  const bashFigure = $derived(bashDiffFigure(bashDiff));

  /**
   * Whether the change only adds, which is what a file the call created is.
   *
   * **Then there is no old side, and no old-number column to draw**: a fixed
   * column of blank numbers is the width of a gap on every line of a new file.
   * Read across every part of the change, not per hunk: a file is new or it is
   * not, and one of its hunks having an old side is what says it is not.
   */
  const added = $derived(
    patches.length > 0 &&
      patches.every((piece) =>
        piece.kind === 'hunk' ? piece.lines.every((line) => line.old === null) : piece.old === '',
      ),
  );

  /**
   * Whether the change created the file rather than edited one.
   *
   * **Every line added is not enough**: an insertion with no context is also
   * all additions. A create is the hunk git writes for a new file, from line
   * zero, or the call's own two sides with no old one.
   */
  const createdChange = $derived(
    patches.length > 0 &&
      patches.every((piece) =>
        piece.kind === 'hunk'
          ? piece.header.startsWith('@@ -0,0 ') && piece.lines.every((line) => line.old === null)
          : piece.old === '',
      ),
  );

  /**
   * A markdown file the call created, which renders as the document it is.
   *
   * **Nothing in it changed**, so there is no change to mark: every line is
   * an addition, and drawing the whole file green says only that it is new -
   * which the marks line already says with `+N -0`. It reads as a Read of the
   * same file instead.
   *
   * **And no definition can be lost by rendering it**, because nothing is
   * being marked: the document draws as a Read of it would, definitions
   * included in the source and invisible in the rendering.
   */
  const createdMarkdown = $derived(
    isEdit(call.name) && formatOf(call.title).kind === 'markdown' && createdChange,
  );

  /**
   * Whether a mutation's patch is a markdown change drawn as a rendered
   * diff. A changed reference-style definition falls back to the source
   * diff: a rendered view cannot show a definition, and a sentinel in one
   * breaks the definition and every reference to it.
   */
  const markdownPatch = $derived(
    isEdit(call.name) &&
      formatOf(call.title).kind === 'markdown' &&
      (createdMarkdown || !hasDefinitionChange(patchLines(patches))),
  );

  const tail = $derived(rest.map((piece) => piece.kind).lastIndexOf('text'));

  /**
   * Whether the change is the call's own two sides, which have no position.
   *
   * A hunk the CLI wrote carries line numbers, and the columns for them; the
   * two sides an input carries have none, and two empty columns are the width
   * of a gap on every line of it - so the columns go with the numbers.
   */
  const bare = $derived(patches.length > 0 && patches.every((piece) => piece.kind === 'diff'));

  /** The new side of the change, as the source a created document renders. */
  const newSideText = $derived(
    patches
      .flatMap((piece) =>
        piece.kind === 'hunk'
          ? piece.lines.filter((line) => line.kind !== 'del').map((line) => line.text)
          : piece.new === ''
            ? []
            : piece.new.split('\n'),
      )
      .join('\n'),
  );

  /**
   * What an image result draws under its picture: every piece the picture is
   * not.
   *
   * The `<img>` above IS the drawing of the result's own image block, so that
   * piece does not draw again; the rest - the path a screenshot was saved to,
   * the code that produced it - reached the page nowhere while the picture drew
   * from a branch of its own.
   */
  const aside = $derived(rest.filter((piece) => piece.kind !== 'image'));

  /**
   * The size of a mutation's change, as the one line under its diff, or `null`
   * for a call whose row draws no diff at all.
   *
   * Built here rather than in the markup: the line is one run of figures, and
   * the marks that follow it are the only parts that are elements.
   */
  const size = $derived(
    call.mutation === null || call.mutation.hunks === 0
      ? null
      : `${call.mutation.hunks} ${call.mutation.hunks === 1 ? 'hunk' : 'hunks'} \u{b7} +${call.mutation.added} \u{2212}${call.mutation.removed}`,
  );

  /**
   * The marks that follow the change's size, each its own element: an edit
   * that replaced every match, one whose file moved, and the size the served
   * page left out when it capped this call's record (#2374).
   */
  const marks = $derived([
    ...(call.mutation?.all === true ? ['every match'] : []),
    ...(call.mutation?.outside === true ? ['changed outside this edit'] : []),
    ...(call.mutation !== null && call.mutation.omitted !== null
      ? [omittedText(call.mutation.omitted)]
      : []),
  ]);

  /**
   * The tone the kind's glyph takes once the call settles - green came back,
   * red failed - and nothing while it still runs: the loader is what says so
   * then.
   */
  const tone = $derived(
    call.status === 'completed'
      ? ' ok'
      : call.status === 'failed' || call.status === 'killed'
        ? ' err'
        : '',
  );

  /**
   * The sub-agent instance this call dispatched, when it is one.
   *
   * A dispatch row draws the INSTANCE's liveness rather than the call's own:
   * the launch-ack answers the call in a second while the agent runs on for
   * minutes, so the call's status alone would draw a finished row over work
   * that is still going.
   */
  const card = $derived(subagents.by(call.id));

  /** Whether the row reads as work in flight, which for a dispatch is the instance's own answer. */
  const running = $derived(
    card === undefined
      ? call.status !== 'completed' && call.status !== 'failed' && call.status !== 'killed'
      : card.running,
  );

  /**
   * Whether the call carries a task, read as a VALUE like `running` above.
   *
   * **The property could not be read straight in the ask's effect**: the fold
   * hands the row a new object on every frame, and a read off it would re-run
   * the effect per frame - which on the running path asks again and re-arms
   * the tick's phase with it. A derived boolean notifies only when it moves.
   */
  const backgrounded = $derived(call.backgrounded);

  /**
   * Whether the row's output box follows a run in flight.
   *
   * It is what the live mark draws from and what makes a read that found
   * nothing read as "not appeared yet" rather than as a file that is gone -
   * both facts a settled row cannot have.
   */
  const liveTail = $derived(backgrounded && running);

  /**
   * Watch the call's own output while the row is open on a run in flight, and
   * ask once when it settles.
   *
   * **A running call's file is there from launch** - the CLI streams the
   * command's output to it and the path composes from the launch frame's
   * session and task ids and the seat's cwd slug, no prose read. While the
   * row is open and the call is backgrounded and running, the row holds a
   * watch: the server pushes the tail as the command writes and its last push
   * is the ending tail. Closing the row, unmounting it, the call settling,
   * losing its task, or leaving the background stops the watch.
   *
   * **The settle is one read, once.** A settled row's open asks
   * `onreadoutput(callId, true)`, a final ask that supersedes a fresh
   * non-final read the column still has outstanding (never a fresh final
   * one). The id asked in this open is remembered, so a re-fold asks
   * nothing; closing the row forgets it, so a re-open asks again, which is
   * what heals a file that went away between visits.
   *
   * **Not once per re-fold.** The fold hands this row a NEW object on every
   * frame its turn appends, so an effect that depended on the call would act
   * per frame of the row's own streaming turn. `running` and `backgrounded`
   * are read as values, so the watch and the one-shot ask are armed by the
   * transitions and never re-armed by the fold.
   *
   * **The calls run untracked.** The callbacks touch the outputs store's
   * bookkeeping and the column's `readOutput` reads props, and an effect that
   * tracked those reads would be invalidated by every posted answer, turning
   * the one-shot settle read into a poll per answer.
   */
  let asked: string | null = null;

  $effect(() => {
    if (!opened) {
      asked = null;
      return;
    }
    if (!backgrounded) return;
    const id = untrack(() => call.id);
    if (running) {
      const watch = onwatchoutput;
      if (watch === null) return;
      untrack(() => watch(id, true));
      return () => untrack(() => watch(id, false));
    }
    const ask = onreadoutput;
    if (ask === null) return;
    if (asked === id) return;
    asked = id;
    untrack(() => ask(id, true));
    return;
  });

  /** The output the read answered with, read only while the row is open. */
  const readback = $derived(opened ? (outputs.of(call.id) ?? null) : null);

  /** Whether the call failed, which a forge row states on the row itself. */
  const failed = $derived(call.status === 'failed' || call.status === 'killed');

  /**
   * The card the chips and figure draw from. The fold builds no card for a
   * settled call with no result, so a failed call carries none and draws its
   * reason as the tail - except a partial-failure vault batch, whose `is_error`
   * result still carries its results card and draws with its chips.
   */
  const forge = $derived(call.forge ?? null);

  /** The decision the row's own words draw from: none while the row says it failed. */
  const decided = $derived(failed ? null : call.decision);

  /**
   * A failed forge call's own reason, as the row's tail: the first line of the
   * error the fold unwrapped, with the detail left to the body that keeps it.
   *
   * Read off the ROW's kind rather than the card, which a failed call has none
   * of by construction - the reason is what a failure draws AS - except a
   * partial-failure vault batch whose results card draws its chips and title
   * on the row instead of the first line of the results JSON. `null` for a row
   * that did not fail and for one whose failure said nothing: a mark with no
   * words after it is a word a reader cannot act on.
   */
  const failure = $derived(
    call.row.kind !== 'forge' || !failed || forge !== null ? null : reasonOf(call.body),
  );

  /**
   * The row's tail: the failed call's reason, or the card's own when the call
   * answered cleanly with something a reader must see at the row - a despawn
   * refused at a dirty worktree. `null` draws no tail.
   */
  const rowTail = $derived(
    failure !== null ? { text: failure, tone: 'bad' as const } : (forge?.tail ?? null),
  );

  /** The proportion the card asks the row to meter, if it asks for one. */
  const meter = $derived(forge?.meter ?? null);

  /**
   * A failed call's own reason, as the row's tail draws it.
   *
   * Two shapes reach a forge row: the CLI's error envelope, which the fold
   * unwraps into an `error` piece, and a plain-text result - which is what an
   * MCP tool's own `is_error` answer arrives as, with no envelope at all.
   * Either way the first line is the tail and the body keeps the whole of it.
   */
  function reasonOf(body: CallBody[]): string | null {
    const error = body.find((piece) => piece.kind === 'error');
    if (error !== undefined) return error.message;
    const text = body.find((piece) => piece.kind === 'text');
    return text === undefined ? null : firstLine(stripEscapes(text.text));
  }

  /** The row's mark: the card's own where it named one, else its family's. */
  const glyph = $derived(forge?.glyph ?? iconOf(call.row));

  /**
   * Whether the row's text brightens, which is the narrower condition the
   * group's own rule uses: a call that has a frame in hand. A dispatch takes
   * the instance's answer instead, so it brightens for as long as the agent
   * actually works rather than for the second the ack takes.
   */
  const bright = $derived(card === undefined ? call.status === 'in_progress' : card.running);

  /** The kind glyph's tone, off the instance when this row carries one. */
  const shownTone = $derived(
    card === undefined ? tone : card.failed ? ' err' : card.running ? '' : ' ok',
  );

  /**
   * The figures a settled dispatch draws at the row's right: how many calls
   * it made, the tokens it spent, and how long it took. Tokens and the clock
   * come from the usage the CLI reported, so each draws only when it is
   * there; the call count always is.
   */
  const figures = $derived(
    card === undefined || card.running
      ? null
      : [
          `${card.calls} ${card.calls === 1 ? 'call' : 'calls'}`,
          card.usage === null ? null : `${tokens(card.usage.total_tokens)} tokens`,
          card.usage === null ? null : duration(card.usage.duration_ms),
        ]
          .filter((part) => part !== null)
          .join(' \u{b7} '),
  );

  /**
   * The open row's own dispatch transcript, fetched on expand and watched
   * while the row is open (`dispatches.svelte.ts`). A shut row reads nothing
   * and holds no entry; the store's frames are the only input the timeline
   * reads, so an arriving page frame never feeds it.
   */
  const isDispatch = $derived(card !== undefined);
  const hasDispatch = $derived(dispatch !== null);
  /** The call id as a value: a re-fold hands a new leaf object with the same id. */
  const callId = $derived(call.id);
  const view = $derived(
    card !== undefined && opened && dispatch !== null ? dispatch.view(callId) : undefined,
  );
  const sub = $derived(
    view?.state === 'ready'
      ? dispatchFrames(view.messages, callId, running, vaultAskPending)
      : null,
  );

  /**
   * Open the dispatch while the row is open and close it on collapse or
   * unmount. A closed row holds no entry and sends nothing; a re-expand opens
   * fresh and asks for the newest page again.
   *
   * The binding is read untracked so a parent re-render that hands a new
   * binding object does not close and refetch a row the reader has open; the
   * binding snapshots its seat and connection at creation, so its teardown
   * closes the entry that binding opened even after a seat switch. The effect
   * tracks whether the row IS a dispatch row, whether it is open, and the call
   * id (a string, so a re-fold with the same id changes nothing).
   */
  $effect(() => {
    if (!isDispatch || !opened || !hasDispatch) return;
    const rows = untrack(() => dispatch);
    if (rows === null) return;
    const id = callId;
    untrack(() => rows.open(id));
    return () => untrack(() => rows.close(id));
  });

  /**
   * The row's own summary and the Load earlier control, plus whether that
   * control holds keyboard focus.
   *
   * **The control goes when the last earlier page leaves no cursor**, taking
   * the focused button out of the DOM and letting Chromium drop focus to the
   * document body - the next Tab then lands in the composer. When the cursor
   * is spent while the control held focus, focus moves to the row's own
   * `<summary>`, a stable focusable element in the same `<details>`, so the
   * keyboard stays on the row. A trimmed page that still leaves an earlier
   * one keeps the button and its focus.
   */
  let rowSummary = $state<HTMLElement | null>(null);
  let olderButton = $state<HTMLButtonElement | null>(null);
  let olderFocused = $state(false);

  $effect(() => {
    if (!olderFocused) return;
    const current = view;
    const button = olderButton;
    if (button !== null && button.isConnected) return;
    olderFocused = false;
    if (!opened || current === undefined || current.cursor !== null) return;
    if (rowSummary !== null) rowSummary.focus({ preventScroll: true });
  });

  /**
   * Retry the failed earlier page, keeping keyboard focus in the row.
   *
   * **The pressed Retry button is swapped out for the in-flight status**, so
   * without a handoff focus would drop to the document body and the next Tab
   * would land in the composer. Load earlier stays mounted and focusable
   * beside it, so focus moves there before the branch swaps.
   */
  function retryEarlier(): void {
    if (olderButton !== null) olderButton.focus({ preventScroll: true });
    dispatch?.earlier(call.id);
  }

  /** Whether this dispatch owns its RESULT text on the row: only a foreground
   * one does. A backgrounded instance's result is the launch ack, so neither
   * that block nor the transcript path draws for it - its task facts do. */
  const grounded = $derived(card !== undefined && !card.backgrounded);

  /** The meta line's own pairs: what the CLI said about the task itself. */
  const meta = $derived(
    sub === null
      ? []
      : (
          [
            sub.model === null ? null : ['model', sub.model],
            sub.taskType === null ? null : ['task', sub.taskType],
            sub.taskId === null ? null : ['agent', sub.taskId],
            sub.depth === null ? null : ['depth', String(sub.depth)],
            sub.isolation === null ? null : ['isolation', sub.isolation],
          ] as ([string, string] | null)[]
        ).filter((part): part is [string, string] => part !== null),
  );
</script>

<details
  class="leaf"
  class:running={bright}
  bind:open={opened}
  data-k={`call-${k}`}
  data-callid={call.id === '' ? undefined : call.id}
  data-sg={card?.dispatch_id}
>
  <summary bind:this={rowSummary}>
    <Icon name={card === undefined ? glyph : 'subagents'} class={`gl${shownTone}`} />
    {#if card !== undefined && card.failed}
      <!-- A shape, not the glyph's tint alone: a failed instance and a clean
           one must not differ by colour only on a closed row - and the cross
           leads the ring, because `failed` can land before the roster settles
           the task. -->
      <Icon name="x" class="gl err" />
    {:else if running}
      <span class="st"><span class="ring"></span></span>
    {/if}
    <span class="tn">{call.title}</span>
    {#if call.providerState !== undefined}
      <!-- The provider state the assistant message before this call carried:
           anchored here rather than drawing a row of its own, with the block
           itself behind the raw control in the body. -->
      <span class="fam-chip" title={call.providerState.text}>provider state</span>
    {/if}
    {#if call.stop !== null}
      <!-- The task a `TaskStop` ended, stated on the row: the CLI sends no
           ending for it, so this is the stop's only mark without opening. -->
      <span class="fam-chip bad" title={`stopped task ${call.stop}`}>stopped</span>
    {/if}
    {#if call.denied !== undefined}
      <!-- The CLI's own subtype, worn where the refusal settled the row: the
           frame draws here rather than as a notice under a call it repeated
           (#2764). -->
      <span class="fam-chip bad">{call.denied.mark}</span>
    {/if}
    {#if card !== undefined && (card.agent_type !== null || card.backgrounded || figures !== null)}
      <span class="sg-fields">
        {#if card.agent_type !== null}
          <span class="sg-ty">{card.agent_type}</span>
        {/if}
        {#if card.backgrounded}
          <span class="sg-chip">background</span>
        {/if}
        {#if figures !== null}
          <span class="sg-fig">{figures}</span>
        {/if}
      </span>
    {/if}
    {#if meter !== null}
      <!-- The one proportion a card can carry, drawn where the number it is
           the proportion OF is: capacity's live-against-cap. The bar is the
           chips' own numbers drawn, never their substitute. -->
      <span class="fam-meter" role="img" aria-label={`${meter.fill} of ${meter.of}`}>
        <span
          class="fam-f"
          style={`width: ${Math.round((meter.fill / Math.max(meter.of, 1)) * 100)}%`}
        ></span>
      </span>
    {/if}
    {#if forge !== null}
      {#each forge.chips as chip, at (at)}
        <span class="fam-chip {chip.tone}">{chip.text}</span>
      {/each}
      {#if forge.figure !== null}
        <span class="fam-fig">{forge.figure}</span>
      {/if}
    {:else if decided !== null}
      <!-- A decision's row carries its answer the same way: the word it reads
           as, the number beside it, so a closed row states the decision. -->
      {#each decided.chips as chip, at (at)}
        <span class="fam-chip {chip.tone}">{chip.text}</span>
      {/each}
      {#if decided.figure !== null}
        <span class="fam-fig">{decided.figure}</span>
      {/if}
    {/if}
    {#if rowTail !== null}
      <!-- A call that failed says why on the row itself, after the title: the
           reason is the one thing a reader acts on, and the body keeps every
           word of it. A card whose clean answer refused something - a despawn
           at a dirty worktree - says that there too. -->
      <span class="fam-tail {rowTail.tone}" title={rowTail.text}>{rowTail.text}</span>
    {/if}
    {#if bashFigure !== null}
      <span class="fam-fig">{bashFigure}</span>
    {/if}
    <Chevron />
  </summary>

  {#if opened && sub !== null}
    <!-- The instance's own expansion: the brief it was given, what it is
         doing now, and every call it has made with what each came back with.
         The frames carry the instance's work in full; the card's tail caps at
         four, and the record's usage covers the figures. An earlier page of
         frames is asked for by the load-earlier control above them. -->
    <div class="body">
      {#if view !== undefined && view.cursor !== null}
        <div class="sg-older-row">
          <button
            class="sg-older"
            type="button"
            bind:this={olderButton}
            aria-disabled={view.earlierInFlight || undefined}
            onfocus={() => {
              olderFocused = true;
            }}
            onblur={(event) => {
              const button = event.currentTarget;
              if (event.relatedTarget !== null) {
                olderFocused = false;
                return;
              }
              // Chromium fires blur with a null relatedTarget while removing a
              // focused node, before it disconnects; jsdom fires none. Defer
              // the clear and keep the flag while the button stays connected,
              // so the effect above sees it go with the cursor instead.
              queueMicrotask(() => {
                if (button.isConnected && document.activeElement !== button) {
                  olderFocused = false;
                }
              });
            }}
            onclick={() => {
              if (view.earlierInFlight) return;
              dispatch?.earlier(call.id);
            }}
          >
            Load earlier
          </button>
          {#if view.earlierInFlight}
            <span class="sg-pr" role="status">Loading earlier...</span>
          {:else if view.earlierError !== null}
            <span class="sg-older-err" role="alert">{view.earlierError}</span>
            <button class="sg-retry" type="button" onclick={retryEarlier}> Retry </button>
          {/if}
        </div>
      {/if}
      {#if sub.brief !== null}
        <!-- The brief is markdown, as prompts are: rendered, not spooned out
             as raw text with its structure collapsed. -->
        <div class="sg-brief">
          <span class="sg-lb">brief</span>
          <Prose text={sub.brief} />
        </div>
      {/if}

      {#if sub.lines.length > 0}
        <div class="sg-tl">
          {#each sub.lines as line (line.key)}
            {#if line.kind === 'call'}
              <!-- The instance's calls are the session's own tool rows: the
                   same component, the same glyph and body, because a second
                   rendering of the same facts is a second thing to keep in
                   step. -->
              <Call
                call={line.leaf}
                k={line.leaf.id}
                open={opensByDefault(
                  line.leaf.name,
                  line.leaf.body,
                  line.leaf.decision,
                  line.leaf.bashDiff ?? null,
                )}
                {vaultAskPending}
              />
              {#if line.leaf.status !== 'completed' && line.leaf.status !== 'failed' && line.leaf.status !== 'killed' && sub.beats.has(line.leaf.id)}
                <div class="sg-hb"><span class="ring"></span>heartbeat</div>
              {/if}
            {:else if line.kind === 'thought'}
              <Thought text={line.text} />
            {:else if line.kind === 'hook'}
              <!-- The instance's own stop-hook batch, drawn as the session
                   draws a batch: the count on the row, every hook behind it. -->
              <Hooks batch={line.batch} />
            {:else if line.kind === 'notice'}
              <!-- The session's notice face: the level is its glyph and the
                   wire's own subtype is its chip, so a refusal inside a
                   dispatch reads as the refusal it is rather than as a plain
                   line nobody styled (rule 25). -->
              <div class="sg-pr sg-refusal">
                <Icon name="error" class="gl err" label="error" />
                <span class="tn">{line.text}</span>
                <span class="chip">{line.mark}</span>
              </div>
            {:else if line.kind === 'marker'}
              <!-- The provider continuation block with no call to anchor to:
                   the session's own marker row, its payload behind the open,
                   never the refusal line (rule 25). -->
              <Notice notice={line.notice} />
            {:else}
              <div class="sg-pr"><Prose text={line.text} /></div>
            {/if}
          {/each}
        </div>
      {:else}
        <!-- A ready page whose only frames are the dispatch's own carries no
             transcript line: say so under the brief, as the empty state does. -->
        <div class="sg-pr">No agent transcript yet</div>
      {/if}

      <!-- The task facts, for both carriers: only the transcript PATH is
           dropped for a backgrounded instance, whose own text is the launch
           ack and says nothing a reader acts on - the facts are the
           instance's either way. -->
      {#if meta.length > 0 || (grounded && sub.outputFile !== null)}
        <div class="sg-meta">
          {#each meta as [label, value], at (label)}{#if at > 0}
              &#183;
            {/if}<span>{label}</span>
            {value}{/each}{#if grounded && sub.outputFile !== null}<br /><span>output file</span>
            {sub.outputFile}{/if}
        </div>
      {/if}

      {@render dispatchResult()}
    </div>
  {:else if opened && card !== undefined && view !== undefined && view.state === 'empty'}
    <div class="body">
      <div class="sg-pr">No agent transcript yet</div>
      {@render dispatchResult()}
    </div>
  {:else if opened && card !== undefined && view !== undefined && view.state === 'unavailable'}
    <div class="body">
      <div class="sg-pr">Agent transcript not available</div>
      {@render dispatchResult()}
    </div>
  {:else if opened && card !== undefined && view !== undefined && view.state === 'failed'}
    <div class="body">
      <div role="alert">
        <div class="sg-pr">Could not load the agent transcript</div>
        {#if view.failure !== undefined && view.failure !== null && view.failure !== ''}
          <div class="sg-pr">{view.failure}</div>
        {/if}
      </div>
      {@render dispatchResult()}
    </div>
  {:else if opened && card !== undefined && hasDispatch}
    <!-- The dispatch row is open and its page has not answered yet: the facts
         the row was opened for are still on their way. -->
    <div class="body">
      <div class="sg-pr" role="status">Loading agent transcript...</div>
      {@render dispatchResult()}
    </div>
  {:else if opened && call.image !== null}
    <!-- The picture the call read, drawn only while the row is open: decoding
         a screenshot is real work, and a column of closed rows must not pay
         it. The harness's own line about it rides under as the caption, and
         the result's text rides under that: the picture is one block of the
         result, not the whole of it. A Bash result's edit diff rides under
         the aside the same way so the summary figure and open body agree. -->
    <div class="body">
      <div class="shot">
        <img src={`data:${call.image.mime};base64,${call.image.data}`} alt={call.title} />
        {#if call.imageNote !== null}
          <div class="note">{call.imageNote}</div>
        {/if}
      </div>
      {@render pieces(aside)}
      {#if bashDiff !== null}
        <BashDiff diff={bashDiff} />
      {/if}
    </div>
  {:else if opened && call.skill !== null}
    <!-- A `Skill` call's own result is the CLI's launching line; the row opens
         onto the skill itself, which is what anyone opening it wants to read. -->
    <div class="body">
      <Prose text={call.skill} />
    </div>
  {:else if opened && call.decision !== null}
    <!-- The result's own JSON is the same facts undressed; the block is how
         they read, and an unreadable result never reaches this branch. -->
    <div class="body">
      <Decision decision={call.decision} />
    </div>
  {:else if opened && call.forge !== null}
    <!-- The result's own JSON is the same facts undressed; the card is how
         they read, and an unreadable result never reaches this branch. A
         failed forge call carries no card, so its reason draws below the way
         every failure draws - except a partial-failure vault batch, whose
         results card draws here with its chips. -->
    <div class="body">
      <Forge card={call.forge} {glyph} />
    </div>
  {:else if opened && (call.body.length > 0 || readback !== null || bashDiff !== null)}
    <div class="body">
      {#if hits !== null}
        {#each hits as hit, at (at)}
          <!-- The location and the line are two elems: one run with a
               newline in it collapses here, and the hit then draws as a
               single line with its own location run into its text. -->
          <div class="searchhit">
            <div class="where">
              <span class="ln">{hit.line}:</span> <span class="fl">{hit.path}</span>
            </div>
            {#if hit.src !== ''}<div class="src">{hit.src}</div>{/if}
          </div>
        {/each}
      {:else}
        {#if patches.length > 0}
          {#if markdownPatch}
            {#if createdMarkdown}
              <!-- A created file has no change to mark: it renders as the
                   document it is, the row's `+N -0` saying it is new. -->
              <MarkdownPanel text={newSideText} />
            {:else}
              <!-- A markdown change draws as rendered markdown, removals kept
                   inline and struck; the source diff is not shown under it. -->
              <MarkdownDiff pieces={patches} />
            {/if}
          {:else}
            <!-- The patch box: the CLI's hunks and a call's own two sides,
                 with the file's grammar and GitHub's tinted grounds. -->
            <DiffCode pieces={patches} path={call.title} {added} {bare} />
          {/if}
        {/if}
        {@render pieces(rest)}
        {#if bashDiff !== null}
          <BashDiff diff={bashDiff} />
        {/if}
        {#if readback !== null}
          <!-- The command's own output, asked for on the open and on the tick
               while it runs: the tail the task read back, or a named reason
               there is none - never a blank. The escapes come off HERE, which
               is the page's job: the read hands over what the command wrote. -->
          {#if readback.kind === 'lines' && readback.lines.length > 0}
            {#if liveTail}
              <!-- The mark that says the box is still being written: a tail
                   that stopped moving and a finished one must not read
                   alike. -->
              <div class="outlive">live</div>
            {/if}
            <div class="panel bodytext"><Ansi text={readback.lines.join('\n')} /></div>
          {:else if readback.kind === 'lines'}
            {#if liveTail}
              <!-- An empty file while the call runs is the same fact as none
                   yet: the command has not written anything so far. -->
              <div class="sg-pr">the output has not appeared yet</div>
            {:else}
              <!-- An empty tail is not nothing said: the file was read and it
                   holds no lines, and an empty box would be the blank the
                   contract forbids. -->
              <div class="sg-pr">the command wrote nothing</div>
            {/if}
          {:else if readback.kind === 'file_gone'}
            <div class="sg-pr">the output file is gone</div>
          {:else if readback.kind === 'no_path'}
            {#if liveTail}
              <!-- The path composes from the launch frame's session and task
                   ids and the seat's cwd slug, so while the call runs an
                   answer with nothing on it is a file the composition has not
                   found yet - and the settled wording, no file was ever
                   recorded, is a claim the row cannot make. -->
              <div class="sg-pr">the output has not appeared yet</div>
            {:else}
              <div class="sg-pr">no output file was recorded for this call</div>
            {/if}
          {:else}
            <div class="sg-pr">the output arrived in a shape this build does not draw</div>
          {/if}
        {/if}
        {#if tail === -1 && call.note !== null}
          <div class="panel bodytext">
            <span class={call.note.tone ?? undefined}>{call.note.text}</span>
          </div>
        {/if}
        {#if size !== null || marks.length > 0}
          <!-- The size always, then only the marks that are true: a reader acts
               on "every match", on a file that moved, and on an omitted record
               whose size is the only thing left to say.
               On ONE line, because the box is `white-space: pre-wrap`: a
               newline in this template is a newline on screen. -->
          <!-- prettier-ignore -->
          <div class="patchline">{#if size !== null}<span class="patchsize">{size}</span>{/if}{#each marks as mark (mark)}<span class="patchmark">{mark}</span>{/each}</div>
        {/if}
      {/if}
    </div>
  {/if}
  {#if opened && call.providerState !== undefined}
    <!-- The provider continuation state this call's own row carries. The
         block is not reader content; the line names it and the payload stays
         behind one more control (rule 25). -->
    <div class="body prov">
      <div class="provline">
        <span class="tn">{call.providerState.text}</span>
        <details class="raw" bind:open={provRaw}>
          <summary><Chevron />raw block</summary>
          {#if provRaw}<pre>{call.providerState.raw}</pre>{/if}
        </details>
      </div>
    </div>
  {/if}
</details>

<!-- A dispatch's own result text - the launch ack, the hand-back, the
     notification's report - is prose, so it renders as markdown rather than
     as a terminal box: the report is a list and its backticks are code, and
     spooning it out raw showed both. One wrapper for the row's own prose
     voice, so it never reads in the conversation's. It draws whatever the
     transcript state is: a missing sidecar or an empty dispatch must not take
     the Task report away. -->
{#snippet dispatchResult()}
  {#if grounded && call.body.length > 0}
    <div class="sg-result">
      <span class="sg-lb">output</span>
      {@render pieces(rest, true)}
    </div>
  {/if}
{/snippet}

<!-- One statement of how a result's pieces draw, so the picture's branch and
     the body's branch cannot drift apart. -->
{#snippet pieces(parts: RunPiece[], asProse = false)}
  {#each parts as piece, at (at)}
    {#if piece.kind === 'image'}
      <div class="panel bodytext">
        image{#if piece.mime}{' \u{b7} '}{piece.mime}{/if}{#if piece.uri}{' \u{b7} '}{piece.uri}{/if}
      </div>
    {:else if piece.kind === 'error'}
      <!-- A failed call's reason, in the caption chrome rather than a box of
           its own: what happened first, the detail under it. The CLI's
           envelope was read off in the fold, so only the words arrive here -
           and the command leads its own failure the way it leads a settled
           one, or the reason says nothing about what failed. -->
      <div class="errhint">
        {#if call.command !== null}<span class="pfx">$</span>
          {call.command}<br />{/if}
        <div class="m">{piece.message}</div>
        {#if piece.detail !== ''}<div class="d">{piece.detail}</div>{/if}
      </div>
    {:else if piece.kind === 'omitted'}
      <!-- The size a served page left out, drawn in the marks line's own
           style: the same font and size as the figures under a diff, not a
           second kind of drawing (#2374). -->
      <div class="patchline"><span class="patchmark">{omittedText(piece.bytes)}</span></div>
    {:else if piece.kind === 'tools'}
      <!-- prettier-ignore -->
      <div class="panel bodytext">{#if piece.query !== ''}<span class="dim">query</span>{'\u{20}\u{20}'}{piece.query}{/if}{#each piece.loaded as tool, at (at)}{#if at > 0 || piece.query !== ''}<br />{/if}<span class="tsn">{tool.short}</span>{#if tool.wire !== tool.short}{' \u{b7} '}<span class="dim">{tool.wire}</span>{/if}{/each}{#if toolNote(piece.note) !== null}{#if piece.query !== '' || piece.loaded.length > 0}<br />{/if}{toolNote(piece.note)}{/if}{#if piece.query === '' && piece.loaded.length === 0 && toolNote(piece.note) === null}ToolSearch{/if}</div>
    {:else if asProse}
      <Prose text={stripEscapes(textOf(piece))} preserveLines />
    {:else if (mcpParts(call.name) !== null || isBrowserTool(call.name) || forgeToolName(call.name) !== null) && !commandOutput}
      <!-- **An MCP result is markdown, one style for every call, the peer
           card's own.** What a server wrote arrives as markdown - headings,
           lists, fences - and drew raw as itself until this branch (the maintainer,
           live round 2026-10-07); forced line breaks stayed until the next
           one, where they asked the browser's body to follow peer messaging
           (the maintainer: the peer pattern is "showing the style when it is expanded" -
           the lane a peer message's body sits in). A forge host-native tool
           result - bare or legacy `mcp__forge__` spelling - draws as markdown
           in this lane too. Soft breaks flow; a fence
           is where literal lines live. A local command's OUTPUT is not prose -
           and neither is a failed terminal run's, whose lines are the
           compiler's or the test's - so both stay in the terminal box below. -->
      <div class="pbody"><Prose text={stripEscapes(textOf(piece))} /></div>
    {:else if readFormat?.kind === 'markdown'}
      <!-- A Read of markdown renders: the file is prose the page already
           knows how to draw, and its source is not what a reader wants. The
           CLI's line-number gutter comes off, or `#` sits after a number and
           every heading draws as a paragraph. -->
      <MarkdownPanel text={withoutLineNumbers(stripEscapes(textOf(piece)))} />
    {:else if asCode(piece)}
      <Code language={readLanguage} text={stripEscapes(textOf(piece))} />
    {:else}
      <!-- The command a call ran leads its own output: a call given a
           description shows that as its title, and the command would
           otherwise appear nowhere. The break is an element rather than
           a character in the text, so it is a break whatever the box's
           whitespace rule turns out to be. -->
      <div class="panel bodytext">
        {#if call.command !== null}<span class="pfx">$</span>
          {call.command}<br />{/if}<Ansi
          text={textOf(piece)}
        />{#if at === tail && call.note !== null}<br /><span class={call.note.tone ?? undefined}
            >{call.note.text}</span
          >{/if}
      </div>
    {/if}
  {/each}
{/snippet}

<style>
  /* The load-earlier control inside an expanded dispatch: a quiet text button
     above the timeline, in the row's own tokens. `sg-` namespaced like the
     row's own fields; global selectors keep the rest of this component's
     markup unscoped. A finger's target takes the 44 px minimum under a coarse
     pointer. */
  :global(.sg-older-row) {
    display: flex;
    align-items: center;
    gap: 10px;
    flex-wrap: wrap;
  }
  :global(.sg-older) {
    display: inline-flex;
    align-items: center;
    padding: 2px 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    font-size: var(--fs-data);
    cursor: pointer;
  }
  :global(.sg-older:hover) {
    color: var(--text);
  }
  :global(.sg-older[aria-disabled='true']) {
    color: var(--dim);
    cursor: default;
  }
  :global(.sg-older-err) {
    color: var(--bad);
    font-size: var(--fs-data);
  }
  :global(.sg-retry) {
    display: inline-flex;
    align-items: center;
    padding: 2px 0;
    border: 0;
    background: none;
    color: var(--accent);
    font: inherit;
    font-size: var(--fs-data);
    cursor: pointer;
  }
  :global(.sg-retry:hover) {
    color: var(--text);
  }
  @media (pointer: coarse) {
    :global(.sg-older),
    :global(.sg-retry) {
      min-height: 44px;
      min-width: 44px;
    }
  }
</style>
