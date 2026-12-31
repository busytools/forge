# A session

The seat's own page: the conversation in the middle, the projects rail
beside it, and at the foot the [queue pile](./queue.md) in flow just above
the [composer](./composer.md). It is addressed by the seat's slot -
`/session/{org}/{project}/{label}` - so a seat is a URL a deep link can
reach; `/new` and `/resume` swap the occupant and leave the slot alone.

It is drawn from one read of the `session` subject - a snapshot, then the
updates that move it - plus the home's snapshot for the facts that ride a
project's row, the board's snapshot for the row's task, its schedules and its
connector sets, the connection's own `dictate` subject for a live take's
card (a take is one dictation pass), and each open agent row's own dispatch
read on the same connection (a dispatch is one sub-agent run, keyed by the
tool-use id of its `Task`/`Agent` call). The drawing it is held against is
[web-session.html](./web-session.html), beside this page.

## What it draws

| Region | Shows | Read from |
|---|---|---|
| Rail | every declared project grouped by the strongest state among its rows, the current seat marked, a seat running a non-default engine marked with the engine's own word after its name, each project's and seat's asks on the user marked with a glyph and a count, sleepers folded - a fold hiding an ask opens itself, so the mark is visible without expanding it; a seat row's own line names what happened to it - the ask it raised, drawn on the seat that raised it (a thread's question under the thread, the orchestrator's own under the project row), a turn failure, a death with its reason, a refused spawn, or `restarting (N of M)` while forge brings the seat back, and a seat that holds an ask and has also failed draws both lines, the ask first - and the footer carries the account and what it is costing, then the build facts: the server and client versions with their socket numbers, and the non-default engine the seat's last launch resolved when it states one (the built-in engine draws no stamp) | the home's snapshot, the board's snapshot for each row's task, `accounts`, and the seat's header |
| Header | the chip, the seat's own mark, org and name, and the facts: session id, model with its effort, mode, context fill, and the compaction count | `header`, `conversation.compaction_count` |
| Conversation | the turns and everything inside them, in the column's own scroll viewport; an expanded agent row's own transcript, read for that dispatch | `conversation`, and the dispatch read for an open agent row |
| Queue | the prompts waiting, drawn against what is running | `queue`, `queue_ended` |
| Bar | the composer's one bar: a live row of the seat's segments and the running turn's figures, and a body holding the field, an ask, a take or a blocked line | the seat's record, the project's board row, the page's clock, and the composer's own record |

**The chip is the one projects control, and its click is smart.** It
counts seats that want a person - a question, a permission, a failed turn,
never a mere change - and exactly one, not an error, goes straight to that
seat; several, or any failure among them, opens the home to pick from;
none goes home too, from the quiet `projects` word. Hovering it summons
the rail as a peek. It is a real anchor, so keyboard, middle-click and
new-tab all behave. **A thread's row in the rail names the tree it runs
in** when an orchestrator pointed it at one of its own: the path alone, a little
under a failure's sub-row, hung under the thread's own name so that name
stays whole on its line - and on hover it slides left to show whatever
the rail was too narrow for. Its branch and files reading a tree other
than the project's is then expected rather than a fault.

**A seat running the CLI carries an engine chip on its rail row.** The
engine chip after the name reads `CLI`, the engine's own name, with a title
naming the engine; it is drawn only when the seat's last launch resolved the
non-default engine, so a row on the built-in forge engine - and a seat
nothing has launched yet - looks exactly as it did before the mark existed.
It is the same fact the footer's engine stamp states, read per row: a
project's own row and each thread's row carry their own seat's launch, never
the project's configured engine. The word carries the state, so the mark
does not rest on colour alone.

**The header reads the seat, not the app.** The name leads and the org
qualifies it only where the fleet makes the name ambiguous (#1707); the
session id is shown in its slot; effort rides the model it belongs to,
because it is a property of that choice; the context figure is one unit -
how full the conversation is, and how many times it has been cut - and the
compaction count is a control that takes the reader to the latest cut. A
usage nothing has reported draws no track and a dash, never a bar at zero.
Everything the row must fold stays one tap away under `more`.

## The run of rows

Every call, message, thought and notice draws on its own row, in the order
it arrived, and the list only appends: no kind gets a row of its own, the
kind's glyph rides the row that draws it, and nothing rearranges under the
reader. A message is a tool row and so is a thought - the same rows and
marks a run of calls draws - which is what makes traffic and reasoning
read as one system.

**A row's one-line preview is composed, not copied.** A preview built from a
body - a thought, a nudge, an inbound delivery, a queue row, an ending -
joins a table's rows as words, shows a link as its words, and keeps code
literal, so no line carries a block or table mark and none holds a tab stop
of its own.

- **A family row** carries a tool family's glyph: read, search, bash,
  web, lsp, skill, tool search, config, worktree, tool, and the one
  mutation row every edit draws whatever tool it was. An lsp call names
  its operation and its subject - the file it ran on
  (`hover · /Users/you/Projects/forge/client/src/chat/families.ts`,
  with the line it asked about when it named one), or the query a symbol
  search looked for (`workspaceSymbol · renderGroup`), because the glyph
  already says lsp.
  A tool-search call's title names what it asked for until a call completes
  cleanly - completed, result present, not an error, not denied, not
  backgrounded (a backgrounded call's result is only its launch
  acknowledgement). A select list that completed cleanly reads what loaded:
  `loaded 2 tools · vault get, search` when everything asked loaded (loaded
  names in result order), `loaded 1 of 2 tools · tasks list` when fewer did,
  or `nothing loaded · asked tasks approve, list` when none did (short names
  grouped by family; past six names in the asked or loaded list the family
  counts, `loaded 8 tools · tasks 4, agents 3, cron 1`, `loaded 5 of 7 tools
  · vault 2, tasks 3`). A select still pending or in progress, or one that
  failed, was denied, was killed or was backgrounded, reads `select 2 tools
  · tasks approve, list` and claims no load. A keyword search that completed
  cleanly reads `tool search · 'busymail' · 8 matched` (`no match` when none
  matched); a pending, in-progress, failed, denied, killed or backgrounded
  one reads `tool search · 'busymail'` with no suffix. When a tool-search
  result is not an error, its open body states the query and each loaded
  tool as `short name · wire name` (a bare tool's name once, `TaskStop`).
  A denied tool-search call whose result is not an error still lists the
  loaded tools that result named, with its refusal reason under them.
- **A forge call** draws a card for its family - tasks, agents, cron,
  documents, gotify, handoff, review, settings, slack, terminal, vault, voice - and
  the
  System One decisions
  draw as their own family, so a reader scanning for what the session decided
  does not find the three decision calls mixed among its cron and peer calls.
  The handoff's exit call is its own family: its family is handoff, it wears
  the handoff mark rather than the threads one, and it carries the note it
  handed over. A terminal call is the terminal family's: it wears the
  terminal mark, titles itself by the terminal it acted on and what it did -
  `opened terminal 3`, `read terminal 3 · 40 lines` (`read terminal 3 · 40
  lines since the mark` when the call continued from a cursor), `waited on
  terminal 2 for exit`, `waited on terminal 2 for "ready"`, `waited on
  terminal 2 to go quiet`, ``typed `make test` into terminal 1``, `pressed
  ctrl_c in terminal 1` - and a run titles by the description the call gave,
  or by its command when it has none, with that command leading its body
  above the output. It chips the terminal shell's state in words (`running`,
  `exit 2`), keeps `truncated` when a bound cut the text, and
  quotes the screen or the command's own text; a run carries no exit chip: a
  non-zero exit, or a signal kill's 128 + the signal (`Exit code 137` for a
  timeout), answers as a failed call, so the row goes red with the code on it
  and the output under, a cut output marked as such on its last line. A parked
  `terminal__hand_off` says it waits for the person and carries the ask's
  reason. A vault call is the vault family's: it
  wears the key mark, titles itself by the item it touched where the call
  names one (`created login 'bank'`, `moved item ... to the trash`,
  `searched the vault for 'bank'`), chips a pending call `waiting for your
  approval` while any `vault` or `vault_batch` ask is parked in the seat's
  pending asks (the composer's approval card) and `running` while none is
  parked, until the tool result lands - the ask carries no call id, so any
  parked vault ask puts that chip on every in-flight vault call row; a
  declined or sent-back ask clears the parked ask before its error result
  lands, and a cached read that parks no ask draws `running` at once - and a
  find by its count,
  draws a search's rows and a folder list's names, and for a reveal draws the
  paths a read answered - one row per field, the field's name and the private
  temp file it landed in - because a read answers a path and never a value:
  the value never reaches the client at all. A `vault__batch` call draws by
  its action count: while held it titles itself `batching N vault actions`
  (`batching 1 vault action` for one), chipping `waiting for your approval`
  while any vault ask is parked and `running` while none is parked, until
  the result lands;
  once declined, refused or sent back it reads `batch of N vault actions`
  (`batch of 1 vault action` for one) and keeps its failure tail. A batch
  whose result carries per-item results (all applied, partly applied, all
  failed or carrying unknown outcomes) draws its results card, titled
  `applied N of M vault actions` when any
  item failed or an outcome is unknown, or `applied N vault actions` when
  all applied (singular `action` for one action), with chips `N applied`
  and, when any failed, `M failed`, and a per-item results list of each
  action's state, summary and tool. A partially failed batch keeps that
  results card and its chips on the failed row instead of drawing the first
  line of its JSON as the failure tail. A settings call has no success card, so
  its open
  is the payload the tool answered with,
  unchanged: collapsed it says which way the call went and what it touched -
  `settings · read gotify.url`, `settings · write gotify.url, client.theme`,
  `settings · write 4 keys` (one or two keys are named, more are counted),
  `settings · clear client.theme` for a leaf unset, `settings · remove
  accounts.Qwen4-Local` for a declared account's whole entry, and a failed
  account-entry unset (a single-segment `accounts.<name>`) or a dotted
  `accounts.*` path before an approved result settles reads
  `settings · unset <key>`, a settled approved result deciding remove against
  clear, a declined dotted path staying neutral, and a failed unset of any
  key outside `accounts.` still reading `settings · clear <key>` - and a
  write wears `waiting for your approval` while it parks on the dock,
  `declined` if the reader turns it down. A slack call whose answer the card
  does not dress - the token's identity, a conversation's history, a thread,
  a user search, a transferred file - says what it read (`read the history
  of C1`, `searched users for 'alex'`) rather than the family's own noun, and
  an attachment carries its direction and its tense: `uploading
  'brief.pdf'` while the dock still holds it, `downloaded attachment F1`
  once the fetch answered.
- **A browser call** is the browser's, whatever server name carried it.
- **A peer message** draws a card saying which way it went: `sent to` and
  `from` name the counterparty and its org, `failed` carries the
  delivery's own reason, and `whoami` and `list` open onto their facts.
- **A delivery** - a cron fire, a Slack message, a Gotify push, a voice
  note - is a row of its own kind, a cron fire titled by the schedule that
  fired it and a voice note by the note's own first line. A
  Slack row whose block is late adds its age to the title, so a week-old
  message reads as history before the row is opened.
- **A notice is a tool row, in the run's own inset** - a plain one a static
  row with nothing behind it, a provisional one a disclosure that opens onto
  its facts and the frame, and a body-carrying one a folded row (below). An
  info, warning or error line - a rate-limit
  window, an API retry, a turn that failed - draws like a call: a glyph
  carries the level (a circle, a triangle, a circle with an exclamation, so
  the shape says it and not only the tone) and the level word is gone, the
  wire's own type and a retry's attempt ride it as chips, and the delay
  rides a tail. Every notice row that opens onto its frame keeps the breaks
  that frame carried under `pre-line`; a plain notice is one line, its text
  the fold trims, the failure row joining its diagnostic with a separator.
  **A notice whose text is a body draws folded instead** - one clamped
  preview line with the whole text rendered as markdown behind it: a
  sub-agent's ending carries its final report, pages of headings, tables and
  fences, and drawn as a plain notice it was that many pages of raw markdown
  mid-conversation (#3206).
  The orphan skill-body is a notice row too - a plain static row, no
  disclosure, for a body that carries no plumbing line, no command expansion
  and no heading and that no unclaimed Skill call takes by position, under
  the isMeta or isSynthetic mark - and it draws its body's
  breaks, its edges trimmed, marked `multiline` (the maintainer, 2026-12-04). A text block with no words draws no row at all
  (unless it is the only carrier of a file that came with it), and an
  informational frame with no words draws as the provisional notice that
  draws a frame with no face of its own, rather than as a blank line.
- **A nudge** - a chase warning, a thread's kick - is the machinery's own
  words, so it draws as a work row under the board's own mark rather than as
  the reader's: nobody typed it, and it never wears `.mine`. A long one - a
  user-wait nudge - opens on the whole of what it said, the way a thought
  row does. The row is found by the id the machinery minted for the prompt,
  which survives into the transcript, so a reloaded row draws what the live
  one did.
- **A session start** is one row, not one per hook: the firing says what
  fired and how many hooks it carried, and opens onto them. A hook that
  finished without a word draws no row of its own inside it; one that
  failed or is still running stays, and a failed start counts its failed
  hooks in the closed row's words as well as taking the failure tone.
  Every hook still opens onto the whole of what it printed, a start whose
  hooks all finished silent opens onto a line saying so, and a hook
  outside a start keeps a row of its own.
- **A turn's stop hooks draw in two shapes, because most stops carry
  nothing.** A batch that carries something - output, an error, additional
  context, or a stop a hook held back - is one row of the run of rows, at
  the point its frame arrived: `hook summary` counts the batch's actions,
  the row takes the hook glyph and the chevron every call beside it draws, a
  batch that carries errors takes the failure tone and counts them in the
  label, and the row opens onto each hook's command and duration with every
  error and every line of context under them. **A batch that carries nothing
  is the everyday case** - a set of plugin hooks that run on every stop -
  so those collect into one `hooks` chip, counting the batches and opening
  onto every batch's commands and durations. One chip per turn, however many
  stops it ran, and no batch is hidden: the chip is where each one is drawn.
  **The chip keeps the place the turn's first silent stop fired**, so every
  row the turn gains after that stop draws below it, never above it.
  **A sub-agent's batches draw inside its own
  expansion**, among the steps it took, with the same disclosure, from the
  transcript the open row fetched - the session's conversation never carries
  another agent's hooks. And **a
  sub-agent's ending is its dispatch row's own finish**: the row's mark and
  figures change when the agent actually ends, and no "Agent ... finished"
  notice draws beside it. An ending whose call the page does not hold - a
  page opened past it - draws as its own row instead: one line that names the
  agent, with the whole report rendered as markdown behind the fold, because
  a sub-agent's ending is its final answer and the report is not a line. The
  name is the label the CLI writes into the transcript's `<summary>` field
  ("Agent ... finished") when the page came off disk, and the card the agents
  strip reads when it did not - the live frame carries only the report - so
  the row falls back to a bare "Agent finished" only when a dispatch the page
  holds proves an agent and neither the label nor the card names it; a long
  ending that nothing proves is an agent's - no generated label, no card the
  agents strip reads, no dispatch the page holds - keeps a bounded preview of
  its own words instead, and never claims an agent finished. The card's tokens and
  duration ride after the status chip, the same figures the strip shows for
  that instance. **An ending draws folded when it carries a line break or
  runs past 400 characters**, and the report's tables stack like every prose
  table below the 760px container; anything that does neither - a short
  single-line ending, including one whose call the page does not hold - stays
  the plain one-line notice it always was. **A folded ending is a disclosure**: its glyph
  is the level its status word names - red for failed, killed or error, amber
  for a stopped task, the info circle for a clean completion, and the info
  circle for any other word as well, since an unknown word is drawn as
  information - and its status word is the row's chip. **When the dispatch
  row is on the page but the turn where the ending lands would otherwise be
  blank**, the ending draws back as that turn's marker, with its label and
  its level, so the ending's words are not lost with a turn the rule below
  would otherwise omit from the list. **A background command's
  completion is a turn head**, and its `Background command ...` line is the
  head's row: a reloaded conversation shows the stretch where the command
  woke the session as its own turn. The live wire carries that completion as
  a system frame rather than the notice row a page holds, and the two draw
  the same line, so both paths cut the same boundary.
  **A task notification for a task a sub-agent started or ran opens no turn
  once it carries a non-blank `parent_tool_use_id`** - the server stamps the
  owning dispatch's call id there, and a frame the wire already parented is
  read the same way. It draws inside that dispatch call row's expansion in
  the conversation (the expansion's own transcript, below), never as a row of
  the session's own turn; the notification folds onto the call it names and
  adds no line of its own. A sub-agent's notification the server could not
  attribute to any dispatch, carrying no parent, opens its turn as a
  background command's completion does; an agent's own ending stays its
  dispatch row's finish (above). **A
  foreground call's
  own ending folds into its row while that row is still in the run**: a call
  that outlives the CLI's task threshold ends with a system frame whose
  summary is the call's own description, which the row already says, so no
  second line appears - the ending's status does not change that, so a
  failed foreground call folds the same way. The id the frame names finds the
  row, not its position, so two calls sharing a description never take each
  other's ending. An ending whose call row has left the run keeps its
  notice, because the ending is then the news, and any ending - a failure's,
  a stopped task's, a background command's - draws whenever its words say
  something the row does not.
- **An agent call's row draws its card live, and its expansion reads the
  dispatch's own transcript on demand.** A dispatch is one sub-agent run,
  keyed by the tool-use id of its `Task`/`Agent` call. The card - running,
  failed, call count, tokens and duration, the agent type and background mark
  the agents strip reads - keeps updating live from the session record whether
  the row is collapsed or open; a collapsed row asks for nothing. Opening the
  row registers its `watch_dispatch` first and then sends a `dispatch` read
  for the newest page of that dispatch's frames over the connection. The
  server answers from its per-seat dispatch store - every dispatch's frames
  charged in `[server] conversation_memory_budget_bytes` beside the seat's
  held copy (the server's in-memory copy of the seat's conversation) and
  dropped with it - and falls through to the dispatch's sidecar on disk when
  the store cannot serve the page or for an older dispatch page past what the
  store retained. The store keeps, as a dispatch's own frames, the
  `Task`/`Agent` call frame - the dispatch's witness, recorded when the call
  frame crossed the stream - and at most the newest own task lifecycle frames
  (`task_started` and `task_notification` per kind, repeated `task_progress`
  coalesced to the newest or dropped), count- and byte-capped inside the
  dispatch and seat caps (64 MiB per seat, 64 MiB per dispatch and 4,000
  frames) and the total budget (the `conversation_memory_budget_bytes` row in
  [configuration](../../configuration.md)); within the dispatch entry being
  trimmed, a trim drops the oldest parented frames first (marking coverage
  trimmed so a read past the store's oldest frame falls through to the
  sidecar), then the oldest non-witness own frames once no parented frame is
  left (keeping the newest), and never the call frame: the sidecar can serve
  the parented frames again, while the task lifecycle own frames exist only
  in the store. Over the seat's byte cap the store trims the droppable
  dispatch entry holding the most charged bytes, a frame at a time. When the
  seat's store is still over its byte cap with only call-frame-only entries
  left, the store evicts those entries whole (heaviest first), subtracting
  their charge from the store and the total budget, and a later read falls
  through to the sidecar; the call frame of a kept entry is never dropped.
  The sidecar is the sub-agent's own transcript beside the session transcript,
  each sidecar body paired with a metadata file (`.meta.json`) whose
  `toolUseId` links it to its dispatch and whose `parentAgentId` links a
  nested agent; a sidecar read prepends the dispatch's own call frame alone,
  when the main transcript carries it - a nested dispatch whose call frame is
  not in the main transcript resolves it from the parent chain's sidecar rows -
  and a cursor it cannot resolve serves its newest rows instead, the page's
  identity join - matching a frame by its top-level `uuid`, or by its
  serialised shape where it has none - carrying the overlap once. The sidecar
  read spends one aggregate 8 MiB byte budget across every selected sidecar
  body of the dispatch's tree; every selected body must be given its full
  first read window (its newest 1 MiB, or the whole body when smaller) up
  front, or the read refuses and the page answers `unavailable` rather than a
  partial tree. Growth of the loaded windows stops when the budget is spent:
  once every nested sidecar's rows are placed and every selected body with
  unread bytes holds a loaded row, a tree whose first windows fit but whose
  bodies exceed the budget serves pages cut under the page budget, each
  carrying a cursor, until the pagination reaches an unread window that cannot
  be loaded, where the page answers `unavailable`; a tree that cannot place a
  nested sidecar's rows while another selected body still holds unread bytes,
  or grow a body with no loaded row, within the budget answers `unavailable`
  before any page; a nested sidecar that no loaded row names is emitted after
  the root sidecars once every other selected body has reached its start and
  its own body has reached its start or holds a loaded row, its own unread
  rows remaining a frontier, and it stays there once every body is read.
  Every selected sidecar body is a body whose `.meta.json`
  `toolUseId` names the dispatch (a root sidecar), or a descendant of one
  through `parentAgentId` (a nested sidecar). **A nested sidecar's rows are
  placed after the row naming its dispatch** - directly after it when the row
  names one, otherwise in that row's tool-use order (a second child of the
  same row follows the first child's block); a nested sidecar no loaded row
  names yet is unplaced until growth reaches its naming row, and one that no
  loaded row names is emitted after the root sidecars once every other
  selected body has reached its start and its own body has reached its
  start or holds a loaded row, its own unread rows remaining a frontier,
  and it stays there once every body is read. A body's read window doubles
  from 1 MiB up to a maximum of
  64 MiB. A body's frontier is the row in the combined dispatch timeline
  where its loaded rows meet its unread older rows, and a page never spans a
  frontier - the read never steps past a frontier into its unread older
  rows; a page's top boundary is the row it stops before: its `before` row
  when that row resolves, or the newest end when `before` is absent or
  cannot be resolved; and a row is cursor-bearing when the fold keeps it and
  its uuid fits the `u:<uuid>` cursor.
  A store entry that never recorded the call frame resolves it through the
  same call-frame read whose frame the sidecar path prepends - the main
  transcript's call row, else the parent chain's sidecar rows for a nested
  dispatch - and falls through to the sidecar only when that read finds none;
  one that trimmed its oldest frames is not complete either. A read that
  reaches the oldest frame of an incomplete entry (unwitnessed or trimmed)
  falls through to the sidecar rather than ending the older-page walk, while a
  complete store answers `empty` at its start. The page is cut under
  the same `[server] more_page_cap_kb` budget as any `more` page: a page that
  serves frames carries at least one, while an empty answer carries none; a
  call and its result stay on the same page by stepping back up to 8 frames
  past the budget to reach the call - a step-back that may exceed the budget -
  and a call further than 8 frames back leaves the result served alone. The
  page carries the dispatch's own frames first - the `Task`/`Agent` call
  frame and the own task lifecycle frames the store kept - then the page slice
  of its parented frames; the own frames count against the page budget and
  sit outside the cursor and cut arithmetic. **A page read and a watch see one
  boundary.** The client registers the watch before it asks for the page; the
  boundary is the seat stream position - the newest numbered seat frame -
  recorded when the server registers the watch when a watch for that dispatch
  is held, else where the stream stood when the ask arrived; the read waits,
  bounded (250 ms), for the server's frame fold (its in-order handling of the
  seat's frames) to consume the seat's frames up to it, so a frame minted
  before it is either in the page or arrives as a `dispatch_frame`. The store page is
  served only when the fold has consumed to the boundary at snapshot time;
  with no copy held yet, a store rebuilding (after a restart, an eviction, a
  reseed, or a copy that fell behind its window), or the fold behind the
  boundary - the bounded wait expired before it reached - the read falls
  through to the sidecar rather than serving the store as a complete page. The open row
  watches the dispatch, so its new frames arrive live as `dispatch_frame`
  pushes - its own task lifecycle frames minted live
  and its parented frames; the seat stream still carries the own frames as
  main chat rows and the parented ones as `dispatch_elided` placeholders. A
  frame the fetched page also carried is joined by that identity, so one line
  draws once. Each open row holds one entry in the page's own entry store,
  keyed by the seat and dispatch id; two open rows naming the same tool-use id
  share one entry and one watch, and the watch ends and the entry drops only
  when the last of them collapses. Collapsing the row sends the watch false
  and drops the fetched frames; opening it again asks for the newest page
  again, and a reconnect re-arms the watch and refetches the newest page for
  every open row, returning a terminal empty, unavailable or failed row
  without frames to the loading line and clearing its failure until the new
  page answers.
- **An open agent row draws its own states, and pages older frames on
  request.** While the first page is out and no frame has arrived the row
  draws `Loading agent transcript...`; when it lands, the expansion draws the
  brief (the prompt the agent call carried), the instance's own calls as the
  session's own tool rows, its thoughts, prose, hook batches and notices, the
  task facts (the meta line: the model, the task type, the agent id, the
  depth, the isolation and, for a foreground instance, the output file) and
  the result (the Task call's result report, drawn as markdown under an
  `output` label; a backgrounded instance's own result is only its launch
  acknowledgement and draws no block). Frames always draw: a buffered or live
  frame promotes a loading, empty, unavailable or failed entry to the ready
  timeline, and a first-page `unavailable` answer keeps the frames already
  buffered. A ready row whose timeline has no lines - its own call frame
  alone - draws the brief and `No agent transcript yet` under it. A first-page
  empty answer - a dispatch the server knows with none yet (a sidecar meta
  exists for it with no frames; a store entry with no frames is treated as
  absent and falls through) - draws
  `No agent transcript yet`. An unavailable answer - an unknown dispatch
  (neither a store entry nor a sidecar meta knows it; a cold seat - the
  server holds no copy of the seat's conversation, after a restart, an
  eviction or an older session - with no sidecar meta naming it), a store
  entry the page cannot serve (unwitnessed with no call row, trimmed, or
  behind the boundary) whose sidecar meta is absent, a sidecar tree whose
  selected bodies cannot each be given a first read window under the sidecar
  read's aggregate 8 MiB byte budget, a sidecar tree the sidecar read cannot
  grow before serving: a nested sidecar's rows unplaced while another
  selected body holds unread bytes, or a body with unread bytes holding no
  loaded row, and the budget is spent or a window reached its cap, a page
  whose top boundary reaches an unread frontier that cannot grow, older rows
  remaining with no cursor-bearing row reachable without stepping past a frontier
  into its unread older rows within the loaded windows and the aggregate byte
  budget, an unreadable sidecar, a malformed dispatch or cursor, or a read
  that did not finish - draws
  `Agent transcript not available`; a dispatch error for the
  seat on a loading entry (a seat forge holds no session for), an ask-less
  `client_message` refusal that echoes no ask (a pre-dispatch server refusing
  the frames as unknown; reached only on a server predating protocol 65), or
  a send the connection could not take draws `Could not load the agent
  transcript` in an alert - with the server's own sentence as a second line
  when the refusal carried one (`client_message` or `dispatch`) - and that
  ask-less `client_message` refusal fails every loading entry on the
  connection and drops their queued asks only on a server predating protocol
  65 (a pre-dispatch server that refuses the dispatch frames as unknown); on
  a protocol-65 server the refusal is for another frame, so a loading entry
  keeps its ask and a later genuine `dispatch_page` answer still draws, while
  a seat-scoped `dispatch` refusal fails that seat's; an entry that already
  holds frames keeps drawing them. That is the dispatch
  read's own failure, not a refused seat read (the server turning the seat's
  subscription down). While older frames remain, a `Load
  earlier` button above the timeline asks for the page above by the server's
  `u:<uuid>` cursor; while that ask is out it stays focusable and is marked
  `aria-disabled` (a press while a page is in flight is ignored) with a
  `role="status"` line reading `Loading earlier...` beside it, and an empty
  answer to an earlier-page ask leaves the timeline drawn and the control
  gone. When the last earlier page lands and the control goes, focus moves to
  the row's summary. A failed
  earlier-page ask keeps the drawn timeline and its cursor, clears the
  in-flight ask, and draws its error beside `Load earlier` with a retry
  control rather than replacing the entry; a seat `dispatch` error also
  clears the in-flight ask on an entry that already holds frames. The button
  is a native control, reachable by keyboard, and takes a 44px target under a
  coarse pointer. A dispatch whose frames are not retained (a cold seat after
  a restart or eviction, or an older dispatch page past what the store
  retained) answers from its sidecar, which resolves nested agents through
  the sidecar metas. A row the reader has not opened holds no entry and sends
  nothing.
- **A read** draws by what the file is, from the same per-format policy the
  Files reader uses: markdown renders as prose, code stays coloured with the
  file's own grammar (a `Justfile` is `just`, a script's shebang names its
  own), and a text file no grammar names draws plain with a caption saying so.
- **An edit** draws its diff the way GitHub does, inside the same panel a read
  draws - the panel's border and ground, with the format on the head when the
  file names one: the hunks with both line numbers, the file's syntax colours on every line,
  the row tinted for a removal or an addition, and the changed words of a
  paired removal and addition tinted darker. **An edit row whose diff draws
  at most 2000 wrapped rows starts open** and stays open until the reader
  collapses it, while a larger diff starts closed and one click still opens
  it. **A change the call's own input carries as two sides** draws the same
  way without positions: the lines the
  two sides share stay as context, and only the lines that differ are
  removals and additions - save a change too large to compare, which draws as
  one removed block and one added block.
  **A markdown edit renders
  instead**: the hunk draws as markdown, in that same panel, with removed
  words kept inline, struck and dimmed, and added words drawn normal; the
  source diff is not shown under it. **A markdown file the call created**
  renders as the document it is, with nothing marked: the change is the
  line-zero hunk a create writes, and the marks line already says the file is
  new. **A plain row** - a command's output, a
  text result - takes the same panel's border and ground, with no format strip;
  a hook run's output keeps the sheet's own inset rule.
  **An edit or a question whose structured record the page could not
  carry** says so on its marks line: an `omitted` figure with its size,
  scaled to the unit the size belongs to (`omitted, 5.0 MB`). On an edit it
  is one more mark beside the hunk count; on a question, which has no hunk
  count, it is alone on that line. A record over the cap
  first keeps the keys the row draws and drops only what nothing reads, so
  a large edit keeps its patch and a Write draws the file it created from
  the call's own input, and a question whose huge typed notes pushed it
  over keeps its `answers`. **A question answered live and the same
  question read from the transcript draw identically** - the cap bounds
  both paths the same way - so the answer card is the card either way.
  Only a record with nothing drawable left falls back to the omission: an
  edit names it on the marks line, and a question draws as its own row,
  its question glyph and the question it asked, opening on the omission.
- **A Bash edit diff** draws inside the Bash row when the call's record carries
  a drawable `bashEditDiff` - one that lists files, sets `skipped` or
  `unavailable`, or reports `moreFiles` above zero. **A Bash row carrying a
  drawable diff opens by default like an Edit row**, staying closed when the
  row draws more than the 2000-row open bound - the command's output rows and
  the diff's rows together, a blank hunk line counting one - and a reader can
  collapse it. A skipped record draws only its caption line, even when it lists
  files, and counts no diff rows; a record that lists no files draws only its
  caption line (with its `diff unavailable` note where set) after the command's
  output. Either way the output still draws above the caption and counts against
  the bound, so the row opens while its output stays within the 2000-row open
  bound. The row's summary states `N files · +A −m`
  beside its title when the record lists files - the listed file count and the
  displayed hunks' additions and removals, with `1 file` for a single file -
  whether the row is open or collapsed, and states no figure when the record
  lists no files, is skipped, or could not be carried. **An open row draws the command's output first, then one patch
  panel** when the record lists files, with a file header per listed file - the
  path, and a `created` chip for a file the command made or a `deleted` chip
  for one it removed, a created file drawn as additions alone - and the Edit
  row's diff grid under each header. The caption under the panel repeats the
  row's figure and appends the literal `N more files` when the record carries
  more changed files than it listed - the wording keeps the plural at a count
  of one - and when no file is listed and the `moreFiles` count is above zero,
  the caption is `N more files` - with the `diff unavailable` note beside it
  when the record sets `unavailable` - and the row states no figure. **The edge
  notes draw rather than staying silent**: `diff skipped (destructive git
  command)` draws alone for a skipped diff, with no panel, figure or
  `moreFiles` caption; `diff unavailable` draws with `changed: <paths>` when
  the record named the changed files, and rides beside the listed files and
  their captions, or beside the `N more files` caption when no file is listed,
  standing alone only when no file is listed and no positive `moreFiles`
  count is present; and the same `omitted` marker an edit draws, with its
  size (`omitted, 5.0 MB`), draws for a record the served page could not carry.
- **A backgrounded call** is held open by its task fact, its result
  saying the command started, and the ending landing later as a frame of
  its own. **Its output box follows a call that is still out**: while the
  row stays open and the call runs, the client watches its output tail on
  the connection, and the server pushes the tail as it grows; the tail the
  row draws carries a `live` mark saying the box is still being written. A
  tail that found nothing while the call runs says the output has not
  appeared yet: the file is there from launch and reads as empty until the
  command's first line lands, so the settled wording about a call that never
  recorded one would be a claim the row cannot make yet. Once the call
  settles the mark goes and the tail is the finished output.
  **A call the `TaskStop` tool stopped has no ending frame of its own**:
  the tool path sends no task frame and no registry change, so its own
  success answer settles the call - in whichever held turn the call sits,
  which is not always the turn the stop lands in - the row states `stopped`
  beside its title, and the processes row stops counting it. A stop whose
  call the page does not hold draws as a row of its own, named with the
  task it stopped.
  **The box draws the command's own colours**: every terminal box reads the
  escape sequences a command wrote - colour, bold, dim, italic, underline -
  into the theme's palette, so a coloured compile looks like the terminal's.
  A sequence the page cannot draw (a cursor move, an erase, the extended
  colour forms) is dropped rather than printed, and a command that wrote no
  colour draws in the box's own tone.
- **A turn's attachment** - a file the prompt carried beside its words - is
  one row per file, naming its mime and stating the size its payload weighs;
  the wire carries no file name, so the mime is what there is to name it by.
  **An image whose payload rode opens onto the picture it was pasted as**, on
  the same disclosure a tool result's image draws, read from the payload's
  own data URL and drawn only while the row is open. A document, and an
  image the wire sent no payload for (a URL, or a read turn's measured row),
  is the line alone - there is nothing to open.
- **A message's image** draws as the closed line of that same file row: the
  picture named, and its source printed beside it. It never opens onto the
  host's bytes - a message is text someone else wrote, so the host it names
  is never asked for.
- **A settled failure with nothing to open onto** says so in words rather
  than drawing an empty body.
- **A `redacted_thinking` block is anchored to the call it continues.** The
  provider returns encrypted reasoning in one, and OpenRouter rides its
  deferred-tools continuation state inside such a block - its `data` starts
  `openrouter-deferred-tools.`, which is how the page tells the two apart. The
  block arrives as its own assistant message right before the `tool_use` it
  continues, so it draws as a `provider state` chip on that call's row: the
  row's open names it (`OpenRouter deferred-tools continuation state`, or
  `redacted thinking` for a block without that prefix) and keeps the block
  itself behind a raw control. When it anchors it is a chip, not a row; when
  it cannot anchor it draws the marker row itself, payload behind the open. A
  peer message's card wears the same chip. Besides a turn whose call is never
  drawn - a `TaskStop`-skipped call, a question card or the question dock, no
  call at all - two cases keep the marker from appearing where a call exists:
  a live turn holds the block until its call arrives, and a second block
  supersedes the first before any call. A sub-agent's block anchors to the
  next call in its dispatch expansion (every call there draws a row,
  questions included) and otherwise draws the same marker row, never a
  refusal line.
- **A frame the page has no face for yet draws as itself, marked
  provisional.** An unknown top-level frame and an unknown content block, and
  the CLI's own system lines for an API error, an informational line and a
  notification, each draw as a notice row whose level is its glyph and whose
  chip is the wire's own type. The open body lists what the frame carried as
  one-line labelled values - an error's message, status and retry, an
  unknown frame's fields - and the frame itself sits behind a second control
  under them, so the payload stays reachable while the row's face is the
  facts. The frame is seen the day it arrives and can be given a real face
  later, rather than being dropped. **A permission refusal draws on the call
  row it refused**, which no result frame will ever settle: the row's chip is
  the wire's own `permission_denied` and its body carries the CLI's reason
  where the result said nothing, so one refusal is one row. A refused
  mutation keeps its diff and the reason rides under it, because the diff
  comes from the call's own input rather than from the result. A refused
  tool search whose result is not an error keeps the loaded tools that
  result listed and draws the reason under them. It draws as
  the notice above only where the fold holds no call row for it - a page
  opened after the call, or a peer message drawn as a card, the one card a
  call never also draws a row for - and the refusal is never dropped. **A
  sub-agent's refusal draws inside the dispatch that owns it**: the frame
  names the agent rather than the dispatch, and the server walks the agent's
  dispatch chain up to the top-level card, so an agent two or three levels
  down still resolves to the expansion that draws it. The refusal rides that
  expansion's call row with the same chip and body, or draws as a notice line
  there - the level glyph and the wire's own chip the session's notice
  carries - when the expansion holds no call row for it. A refusal no
  instance owns - a task the roster never linked - stays at the session's
  level. The expansion reads those frames from the dispatch's own transcript
  on demand; a cold seat or an older dispatch page past what the store
  retained reads that dispatch's sidecar, which resolves nested agents through
  the sidecar metas so a nested agent's frames draw in the same expansion,
  and a refusal there arrives as the call's errored result. A dispatch whose
  sidecar no meta names draws the expansion's `Agent transcript not
  available` line. **A question
  draws nothing here
  while it waits**: the dock is its row. It draws as a card instead - the
  words the reader was asked, marked `unanswered`, with nothing picked or
  typed under them - the moment its own result lands with no answer on
  record (the reader dismissing the dock), or the turn closes on it, which
  is how a question parked when its session went away ends. A question
  whose result came back an error, or one the CLI refused before it ran,
  keeps its call row instead.
- **A model swap, a memory recall, a local command and a project's
  development intent each draw a row of their own.** A model fallback (and a
  refusal retry, a refusal with no fallback, and the Fable consent gate) draws
  a warning whose words are the CLI's own `content` - or, for the refusal
  retry, which carries none, a line saying the session changed model - and
  whose open body names the trigger, the model it left and the model it fell
  to. A memory recall draws one line saying how many memories the turn was
  given, with the paths and, where the CLI supplies it, the recalled body in
  the open body rather than one row per memory. A local command draws one
  row: the command it ran, with the command's output in its open body. The CLI
  sends the name and the print as one frame (2.1.280) or two (older), and a
  print fills the row the name opened - so a command is one row and not two,
  and there is no assistant message carrying the output, because forge reads
  the raw system frames. A project development-intent frame draws one quiet
  line naming the platform the CLI saw, with the evidence in its open body;
  the CLI's emit cadence is not captured, so the line is a fact about the
  project, not a count of turns.
- **The CLI's own repository events belong to the working-tree chip, not
  the conversation.** A `vcs_state_changed` frame is the tree's own news: the
  tree's chip on the composer's live row says what moved for a moment - the
  kind and, where the CLI attributed it, the branch - and the tree row re-reads
  on the frame rather than at its next staleness window, so no chat row is
  drawn. A `code_change_published` frame keeps a chat row only for the four
  transitions a reader would otherwise miss - `created`, `merged`, `closed`
  and `reopened` - naming the action, the repository and the change number,
  with the URL a reader opens as the quiet tail; every action rides the
  chip's transient line, and the PR row carries its state after the core's
  own lookup, so an edit, a comment or a checkout is not silent - and the four
  that keep a chat row ride both. **The live row is the shown seat's**: a
  mutation on a seat you are not looking at is not drawn, its frame belonging
  to the seat but the line to the one on screen. A chat row's open lists the
  frame's own fields, so a fact the line does not spell is still reachable.
  **Both are events from the live window**: the CLI writes neither to the
  transcript, so a conversation reopened from it shows the tree and the PR
  row, but not the transient line.

The conversation is cut by the server into turns, and the client folds
each turn's frames into its rows; a compaction boundary draws where it
happened, collapsed, with the header's count saying how many and the mark
saying where. **A settled turn ends on its turn row**, and a failed turn
on the failure line just under it.

**The chat window holds main frames only.** A frame a sub-agent ran under -
one carrying a non-blank `parent_tool_use_id` - leaves the chat pages, the
subscribe snapshot, the settled deltas (the `settled_turns` rows a turn end
pushes) and the live chat stream; the cold page read takes the session's own
rows, a resume hands the page only the main frames of its read, and the
sidecar frames a resume folds seed the agent cards, so no sidecar frame
reaches a page. A parented frame still reaches a seat subscriber as a numbered
`dispatch_elided` placeholder - the frame's sequence number and its span (how
many seat numbers the frame stands for), with no content - so seat numbering
and a seat-range repair (the read that refills a gap in a seat's numbered
frames) stay contiguous, and the Home and Board draw no fleet news (no home
row or fleet change) from it either. The agent row's own transcript, read on
demand, is where a sub-agent's frames are drawn.

**A message draws where the CLI starts it, not where it arrived.** Every
prompt - a person's send, a peer message, a cron fire, a Gotify push, a
Slack delivery, a review nudge, the task board's chase, forge's own
continuation - is written to the CLI's queue under an id and draws its row
when the core reports it `sent` (see [the queue](./queue.md)). The board's
chase is queue-first like any delivery on that normal path; a route that
never reached the CLI draws its row at dispatch. Forge's own machinery - a thread
kick, an auto-continue - keeps the arrival row it forges, because nothing
else carries its words. A CLI that reports no lifecycle frames has no
`sent`, and there each row draws at dispatch, or on the init frame when it
was already waiting. A message arriving mid-turn is the pile's card while
it waits; its row then lands inside the running turn if the CLI absorbs it
there, and otherwise as the next turn's first row, under the settled
turn's ending.
That is the CLI's order, which is the order the chat draws.

**A handoff opens a new chat.** When forge replaces a session with a fresh
one that continues from a brief - at a turn boundary past 85% of its window
by default, after a compaction, or when one is asked for - the session
handing over runs its judgment turn: its own last turn, opened by forge's
judgment prompt, where it writes its hand-off note and ends (the swap stops
its background work). The successor's transcript opens with the brief forge
delivered. Each draws as the handoff procedure, wearing the handoff's own
mark and naming itself: the handing-over session's judgment-prompt row
draws folded, its text behind its open, and the successor's brief row draws
open on the whole of what it said. PART 1 is what forge captured at
the swap and what no query can reconstruct - the seat, the working directory,
the branch and HEAD at that moment, the role, how much of the tree was
uncommitted, and the transcript the record names - with one line saying the
live state is queried rather than printed: the board, the threads, the
crons and the files each have their tool, so the successor asks rather than
reading a list that was already going stale. PART 2 is the note the
handing-over session wrote, or its closing text under a `source` label when
the exit call carried none: where things stand, what is in flight with the
id that names it, the decisions still governing the work and why, what
failed, and the exact next action anchored at its repo root or worktree with
the ids that name the work and the commit it is pinned to, so the successor
opens what the note names rather than reading a retelling of it. The note's
live-children line carries the live threads and the session's own subagents,
background commands and worktrees: the swap stops the subagents and commands,
and no query reconstructs their transcripts or output.

**The previous conversation goes with the seat that left.** The chat clears
on the swap rather than carrying the old turns above a seam: the successor
is a new session with its own transcript, and what it draws is its own. The
handoff record keeps the old session's id.

**A row is drawn before the list has measured it.** The virtualised list
places a row on an estimate-derived offset and corrects it the moment the
row reports its own height; drawn rather than left blank, so a fast scroll
through fresh history reads as moving content instead of a black column.
The correction is the list's, and the column's foot and parked anchor
absorb it, so the place the reader holds does not move under the reader.

**A seat's measured heights outlast the column.** Row heights are remembered
per seat in the connection's conversation store, and the list mounts per
seat seeded with them: a seat the reader switches away from and back finds
the rows it already measured at their heights, so a following return lands at
the foot once rather than stepping through fresh estimates, and rows it has
never measured still measure in and are followed. A parked return places its
saved row and stays on it while the rows above report their heights. Its
remembered heights drop when the seat's own lifetime ends - its session
ending or the connection closing - and never on a switch between seats;
mid-lifetime they also shed entries as the conversation changes, pruning
remembered turn sizes against the turns the held conversation carries and row
heights against the rows it keeps, and dropping a whole turn's remembered row
height when that turn splits into parts.

**A turn that draws nothing is not a list item.** The column folds each turn
to ask what it draws: a turn whose fold answers no rows - the CLI status
frames the chat draws nothing for (`thinking_tokens`, a dispatch's
`task_progress`, `background_tasks_changed`), or text blocks with no words
unless they carry a file, and thinking blocks with no words - never reaches
the list, so no empty item sits at the turn's 24px floor as a blank band
between turns. When a conversation with turns has no item to list - its held
turns all fold to no rows, or its newest turn's only row is the running
report held on the composer's live row - the column draws the hold line
`Nothing to show here` in place of the list rather than a blank pane, and
still asks for the page above while one exists and the last trim did not drop
that page; a zero-row tail - a newest page whose held turns fold to no rows
while a cursor for older history remains - whose cursor names a page the trim
just dropped, and a newest-page cut standing, both stop the automatic fill on
this hold line rather than re-asking (see **The automatic fill never chases a
trimmed page** below); a seat with no
turns and no floor cursor keeps its own `Nothing said yet` line. The held row is the one
exception: while the queue holds a queued prompt, the prompt's emptied row
stays as an item at the height it measured (#1890) so the list keeps the
row's height on the send and does not flash when the queue drain hands the
words back to it, and the drain refills that same row. `turnFold`'s memo
answers an unchanged turn, so asking this on a publish costs the turns that
moved and nothing for the rest; a change in the page's task facts (a dispatch
opening or a stop settling) re-folds only the turns that name the changed
call, and the rest reuse their fold.

**A turn too tall to draw as one item is drawn as several.** The list
virtualises its items, so a turn of tens of thousands of pixels handed over
as one item is laid out in full whenever any part of it is on screen, which
is the whole of a long turn built in one frame and the black a reader meets
scrolling up through it. The column reads the fold's row count: a turn whose
fold draws more than 120 rows reaches the list as slices of those rows, each
its own item of at most thirty rows, so the list draws the slices around the
reader and the rest stays data; a turn whose fold draws at most 120 rows is
one item drawn whole. Each slice of those rows is the part, the item the list
virtualises, and the slices keep the turn's own spacing at its head and foot.
A split turn's part zeroes the `.leaves` run's margins on every unit, and the
work's own seam rules zero the first and last unit's outer margin, the same
edge a whole turn draws. A card or a compaction point keeps its own margin at
the seam, and the reader's own `.mine` card keeps its 4px at the first and
last part, against the work's 2px cushion (the maintainer, 2026-12-04). A
settled turn's report row `details.turninfo` (margin 6px 0 2px) matches no
seam rule, so its foot pays 2px margin and 2px cushion, 4px. Nothing is
dropped: the same rows in the same order, however tall the turn.

**A running turn's report row is stood aside before the split.** The pin -
the newest turn's running report row, drawn on the composer's live row (the
first line of its card) and held there for a short beat once the turn ends -
draws it, so it is taken out of the fold ahead of the slice rather than after
it: a last slice holding only that row would draw nothing and still seat the
turn's 24px floor, an empty band between the last chat row and the composer
for as long as a long turn is being written. A turn whose fold holds nothing
else is the same case: its row is omitted from the list while the pin holds
its only unit, and the row draws there again the moment the pin releases it.

**A conversation with a saved place opens at it; everything else opens at
the latest.** A place is the row the reader held and how far into it they
were, kept per conversation - the seat plus the claude session id it runs as
- in memory for the app run. An unmount return (a document, the review, the
files or the home) or a switch away to another seat and back puts the reader
on their row while the seat is one of the eight most recently shown seats,
whose folded conversations the connection holds; a seat opened again on another
connection does the same. A seat shown again after its folded conversation was
released (outside those eight) keeps its subscription live and its record
current - header, strip and file index - and starts from the newest
conversation page the client already holds. It asks one newest-page read to
catch up what arrived while it was not folding; when that starting page
carries at most one drawn row (whatever its state) and a cursor for older
history, the column first asks for the page above it. A loaded page with no
drawn row, holding no turns and carrying a cursor for older history, is not an
empty seat. That page is the server's tail window: the server's held copy of
the seat (the server's in-memory copy of the seat's conversation, charged in
`[server] conversation_memory_budget_bytes`), either rebuilt from a window
whose front is a cut, served from the server's bounded recent-frame ring kept
per seat, after memory eviction over the budget, after the server discarded a
held copy whose update fold panicked while keeping its recent-frame ring, or
because the copy fell behind that window's reach, needing frames the window no
longer holds - or never rebuilt, the copy's own retained window having shed its
front over the server's window cap; either way
the page carries a floor cursor, and a handoff, catch-up or evicted return
delivers that cursor-bearing page to the column. It holds only frames from that
point on, and a page reaching its front carries a cursor naming the history
below instead of the `null` that marks the conversation's first page. That
cursor names the server floor, the tail window's oldest edge. History older
than the floor lives only in the session transcript and draws above the tail
window in the column; the server calls the read below the floor because its
frame numbering increases with time. The column walks that cursor - a
below-floor read, the client's `more` with `before=<floor cursor>`, answered by
the server from the transcript's newest rows. While the client holds a loaded
zero-turn window with a non-null cursor and no refusal - floor-waiting - the
column draws the loading column, its state mark is not `empty`, and the
composer band draws the read wait, `Reading the conversation...`. The read wait
ends when rows land, the read is refused, or the floor ends - an empty
below-floor read (no rows) answers no cursor or repeats the cursor it was asked
with. A repeated-cursor page that carries rows does not end the floor, even
when its rows draw nothing and the window stays at zero turns. Only a loaded
page with no turns and no cursor draws the empty copy, `Nothing said yet`: a
page whose turns all fold to no rows draws `Nothing to show here` instead, and
a floor-waiting window draws the loading column rather than either. A
return to such a seat may show rows a moment later than a held seat, and
scrolling pages the history above. Its saved place is kept while a read that may carry its row is in
flight or owed, while a refused read still stands (reopening the seat re-asks
it when nothing is in flight; a refused conversation that draws no rows - zero
turns, or held turns that fold to no rows - draws a retry control that re-asks
it - the floor cursor for a zero-turn window above a floor, or the adopted
floor cursor of a rows window (the floor an empty newest tail took on, whose
below-floor read is still owed), the refused older cursor (the cursor the
refused older-page read carried) when the refused read was older, the newest
page otherwise; the reader's next scroll or pull asks again only while it
holds an older cursor or a newest-page trim cut stands (whose re-fetch asks
the newest page with no cursor); and a reconnect asks again - never a timed
retry), or while older pages remain loadable, and restored once
the pages carrying its row land; a later entry whose
window carries the row restores the place and clears any give-up mark. It is
forgotten once a complete landed window
with nothing older to load and no read owed still lacks the row. A new
connection's first page holds the newest turns, so it can start below the
reader's row; the restore asks for the pages above it until the list reaches
the row, and a restore whose budget of about a second runs out above the row
lands the reader at the latest and keeps the place unmarked for the next
visit. A restore that exhausts reachable history without the row - the
restore's own older-page landing returning non-empty history with the cursor
it asked from - marks the place given up and keeps it, so a later entry does
not reopen the walk unless its window carries the row. An older page that
comes back empty with no cursor is a failed read rather than an exhausted
history: it does not mark the place given up, and the empty-page beat - a
pacing delay after an empty page that doubles while empty answers repeat -
paces the retry. A place the conversation no longer holds - its row taken by a
compaction or a trim, with nothing left to load - goes to the latest rather
than clamping to whatever row is left. A replacement that names the SAME
claude session id is that conversation reloading, so the place survives it -
unless the place was recorded before any id was known, which goes with the
first id announced; a given-up place is not reopened by the reload, and a
later entry whose window carries its row restores it and clears the mark. A
place the reader gave up, by a send or an answer from this client while the
column is drawn or by scrolling back to the latest, is not restored; a
`/new` or a `/resume` to a different claude session id is a different
conversation and opens at its latest (#1673, #2834).

**A parked column is frozen.** The moment the reader scrolls up, the row
under their eye holds its exact offset - sub-pixel included, so a reflow
above does not move the words they are reading - while the scrollbar grows
with what lands below. Coming back within the 48px notch of the bottom on a
hand or a gesture aiming at the foot follows again; a layout move that
happens to land inside the notch counts as standing at the foot and re-arms
nothing. The circle in the corner, sitting 14px above the conversation
box's bottom edge - the composer top in the in-flow foot - and below the
composer's own stacking context, is the instant jump
there, and it is a 44px target on every client, finger or pointer. **The
circle counts what was missed**: the turns appended after the one the reader
parked at ride a small badge that reads `9+` from nine, and following clears
it. Sending from this client while the column is drawn - the composer, a
takeover answer's note (the words typed in the hand-off's docked ask deck,
sent as a prompt under the answer), the palette - is the reader asking for
the latest, so it goes there and follows; so is answering a prompt card
from here - the question, permission, hand-off, held Slack draft, held
configuration write or vault ask on the dock, or a hand-off from the docked
ask deck on the browser or terminal takeover (one press sends the note and
the answer): the answer resumes the turn, so the column goes to the foot
for the answer and the frames it draws after it. A message the reader sends
from another client, or an answer given from another client, lands where
they are: the message joins the count, while an answer continues the live
turn and adds no turn to the count. A nudge from a page that does not
draw the column, such as filing a review or answering a document on the
document page, leaves their place to reopen.

**The composer is the chat column's in-flow foot, and the conversation box
ends at its top.** The composer is the last flex child of the
column's `<main class="chat">` element, below the conversation box
(`.conv-body`, the box below the header that holds the scrolling
conversation and the queue pile): `position: relative; display: flex; flex-direction: column;
flex: 0 1 auto; min-height: 0; z-index: 7; padding: 0 8px 2px 0`; its body slot
(`.slot`, the card body below the live row) scrolls, and the composer itself
is not a scroll container. The
conversation box shrinks as the composer grows and restores as it shrinks:
it ends at the composer top, while with a pile drawn the scroller (`.conv`)
and its scrollbar end at the pile top, otherwise at the composer top, and no
chat content draws under the composer. The composer's 8px right padding
matches the pile's 8px right margin and the scroller's 8px scrollbar gutter,
so the card and the pile share one right edge at the scrollbar strip's inner
edge (with a layout scrollbar, one that takes space rather than overlaying
the content, the conversation's content edge sits another 8px inside);
nothing sits under it in flow. When the
composer alone is taller than
the room below the header - a very tall card or a short viewport - it
shrinks into the room left after the conversation box's minimum height
(`min(180px, 50dvh)`) and its body slot scrolls internally, keeping its
bottom on screen, with its controls reachable by scrolling the body slot,
while the queue pile and the conversation's last rows stay alive. Layout owns
the composer's height: no script-measured composer height is reserved or
published, and the pile's height is measured only to lift the follow circle;
a seat opened straight onto a dock ask or a blocked line is right from the
first frame. The composer is its own stacking context (z-index 7), so its floating
popovers - the autocomplete menu (`.ac`) and the dictation panel (`.pop`) -
paint above the conversation and the queue pile; in flow the composer sits
below the pile and cannot overlap it. Open popovers move nothing.

**The queue pile sits in flow at the conversation box's foot.** The pile
(including the ending-only line) is a flex child of the conversation box
after the scroller: `position: relative; flex: 0 1 auto; min-height: 0;
max-height: 50%; overflow: hidden; display: flex; flex-direction: column;
z-index: 7; margin: 0 8px 8px 0`. It takes its own height, shrinking the
conversation viewport by the pile's height plus its 8px bottom margin, and
the viewport restores when the pile leaves; the 8px right margin clears the
scroller's 8px scrollbar gutter and lines the pile up with the composer
card's right edge. A pile deeper than half the conversation box is
capped there: the `queued N` header stays pinned above the pile body
(`.qbody`), which scrolls the card list (`.qlist`) and any ending lines
(`.qends`: the refused sends and the queue-ended line) as one region under
the cap, so neither can shrink the other to a sliver. The keyboard walk parks
the body so the face card (the walked row, or the newest while the walk is in
the box) sits at the card stack's foot above any ending lines (at the body's
bottom when the stack overflows it), so it stays visible
when the body can hold it; a new ending line parks the body at its foot to
show it (a reader who scrolled the body up keeps their place), and every
waiting prompt, ending line and retry control stays
reachable. The ending-only pile has no card list or header and holds its
`.qends` lines alone in its body. While a
pile or ending line is drawn the 44px follow circle lifts above the pile's
extent - the pile's own height plus its 8px bottom margin plus the 14px
clearance - and is clamped inside the room below any status line standing
above the conversation (a refusal, catching-up or unread-update line), using that room's
measured height (the conversation
box less its 2px top inset and any status line above the scroller: the
scroller plus the pile and its 8px margin; with no box mounted, the scroller
plus the pile and its 8px margin is the fallback): when the pile's top reaches
the top 72px of that room the circle sits 14px under its top edge, or 14px
above the foot for a room under 72px tall. A laid-out box leaving a room
under 63px (the 44px circle, its 14px foot gap and the 5px badge overhang),
including one collapsed to zero or negative by status lines, hides the circle;
a box reporting no layout (height 0, as in a test harness) leaves it drawn.
While the lift is unclamped the
circle keeps its 14px clearance above the pile and the pile never covers
it; the clamp is a guard for a short conversation box, and in that case the
pile can cover the circle, since the pile paints over it (z-index 7 over 6),
and the composer paints over both. With no pile the circle rests
14px above the box's bottom edge, the composer top, whenever the room is at
least 63px tall.
A change to the composer's or the queue's height while following lands the
foot at the new one; while parked the column restores the reader's row and
anchor, so neither size change moves the row they are reading.

**A following column glides to the foot.** Every append - a row, a card,
the reader's own message - lands the measured bottom over a short ease of
about 160ms, a streamed line and a row that measures taller included, with
the glide repeated until the content settles. **An end that comes UP under a
running ease is settled on where it now is**: a row can correct itself
shorter, and the composer's height can settle as its rows measure,
so a tween the browser clamps to the shorter column lands on the end that is
there - a following reader is never left reading as parked on their own last
pixel. An end that moves DOWN is the
next pass's: the tween keeps the target it set out for and the column pins
again when the growth reports. A first pin, a switch's or a return's, lands
at once, and so does an entry's settle until the list has measured the rows
already in the element. The circle's jump lands at once as well.
`prefers-reduced-motion: reduce` makes every landing instant.

**A layout move is not the reader leaving.** The column's own corrections -
a row measured shorter, the composer's height settling - can carry a
reader a few tens of pixels away from the foot with no hand behind the move. That is the column moving under them, not them
scrolling away, so the follow survives it: a following column lands the foot
again rather than switch the follow off and draw the way back over an end it
never left. Only the reader's own hand - a wheel, a touch, a key, a press on
the scrollbar - stops the follow on a move whose layout changed with it;
where the layout did not change, a small nudge stays the column's and a real
move is the reader's.

**The column's top edge says when it is fetching.** An older page is
asked for as the reader nears the top and answered a moment later;
while it is in flight the wheel has nothing left to scroll, so a small
pill at the top edge says the older messages are loading rather than
leaving the column reading as a dead scroll. The reader's own page is
sized by what the column has measured - about a screen and a half of its
own turns where the turns allow, one turn at minimum - while a walk
toward a distant row keeps the full page. **A conversation that fits the
room has no top to scroll to**, so it asks for the page above on the
fitting state itself and keeps asking as pages land, until the history
fills the room, ends, or the automatic fill stops on a page the trim just
dropped or a newest-page cut standing (see **The automatic fill never chases
a trimmed page** below).

**The held history settles on the newest window.** Reading back through a
seat keeps whatever the reader pulls, and the server answers every page below
its own window from the transcript under the same `[server] more_page_cap_kb`
byte budget as any other `more` page, so a page is never a whole transcript
read. A turn over the budget arrives in pages. **Its pieces draw as separate
turns today**: the page above holds a turn's head and the newest page its
tail, and the list names each piece as its own turn, so one exchange reads as
a prompt turn and a continuation below it. Merging a turn's pieces into one
row is owed on this page, and until it lands the seam is stated rather than
hidden. The connection holds the folded conversations of the eight
most recently shown seats; a seat beyond that keeps its subscription live and
its record current - header, strip and file index - while its folded
conversation is released, so a show of it starts from the newest conversation
page the client already holds, asks one newest-page read (first asking the
page above when that starting page carries at most one drawn row and has a
cursor, whatever the row's state), and scrolling pages the history above. A long walk can still hold more than 8 MiB, and when the
reader comes back to the latest, the oldest pages are dropped until the held
set fits 8 MiB; a seat the reader has left whose conversation is still held
settles on each page that lands while it is away. **A landing is the arrival
of one page or settled-turn delta into the column**, and its landing run is
the contiguous turns it placed, dropped whole by the trim. Dropping is by
whole landing (a page, or a settled-turn delta's turns) - except the newest
page, which may be cut inside down to the live turn - and never under the row
at the column's top edge: a page's rows carry
its landing page's own response cursor, the ask for the page above it, not
the row above them, so a row cut from inside one would be skipped. The older-run
path - the trim dropping the oldest held landing runs, whole at a time -
stops at the subscribe seed's first row (the seed floor: the oldest row of
the page the subscription answer seeded the column with, the one page a
cursor can never name again); when that page is still the newest page, the
newest-page cut may still cut inside it and the no-cursor ask pays it back.
The newest page may be cut inside, down to the
live turn, which is never dropped: `more` with no cursor returns the newest
page again (bounded by `more_page_cap_kb` like any page), so the dropped turns
come back in place, and the cursor walk above the page reaches the rest. The
first page left carries the cursor that re-fetches the stretch above it - the
response cursor of the page the kept top row arrived on, the ask for the page
above that landing, or, when the kept top is the page floor (the top of a
rendered page, not the server floor defined above), that page's own handle.
A cut inside the newest page is different: the kept top's handle names the
place above the whole page, so the cursor walk cannot reach the cut rows - the
no-cursor ask above is what re-fetches them, and a failed one is paced by the
empty-page beat rather than asked per scroll event; a trim dropping rows under
a kept top with no handle of its own, a row a settled delta or live frame
built, arms the same whole-page re-fetch. **The automatic fill never chases a
trimmed page.** The zero-row fill (the automatic ask for the page above that
starts when a loaded page folds to no rows and a cursor remains) and the
fitting-column fill both stop while
the held cursor still equals the cursor a trim just dropped (a zero-row tail
rests on its hold line `Nothing to show here`), and stop while a newest-page
cut stands; the trim guard clears when a landing moves the held cursor on,
when the seat is shown again, when the conversation is replaced or refreshed,
or on a reconnect, and a newest-page cut clears when a newest page lands whole
or the occupant changes. **Every machine-initiated reach ask goes through the
same automatic gate** - the fitting-column fill, the zero-row fill, and the
reach a clamp or pin echo asks in a scrolled column (a scroll event the
column's own pin or the browser's scroll clamp produces, not the reader's
hand) - so none asks while a cut stands. The reader's own pull or scroll-back
and the lift on returning to a seat (the column's move restoring the reader's
held row) keep the reader's own ask, which walks that cursor and re-fetches
the trimmed stretch: the reader's own ask pays a cut with the no-cursor
request, and returning to a fitting column with a standing newest-page cut
pays it once, while a page that lands still over the window leaves the fill
stopped rather than arming a further ask. Either way, scrolling back into a
trimmed stretch asks for it again and the column's top-edge pill says it is
loading. Nothing is made unreachable.

## The live row

One row of segments at the top of the composer's card, in a fixed order: the
browser, the terminal, the agents, the processes, the connectors, the
schedules, the MCP servers, the files, the tree, the review, the tasks, the
monitors. Each segment
draws what it has and nothing else, and the row stands whenever anything has
something to say - a running turn is one of the things it may say, not the
condition for it, because these chips are the home of what the inspector
used to hold. **The row is in the composer's own card**, not a lane above it:
[the composer page](./composer.md) draws its shape and what the body below it
holds, and its [drawing](./web-composer.html) shows every state.

**The browser segment is the slot's door, not a picker** (see
[browser.md](./browser.md)): the badge is drawn for every seat and names the
slot's own tab alone - no page count, no list of the profile's tabs; the
person's windows are never listed or counted; a window born while a live
takeover shows its opener follows in there, and a followed window can be
reopened from the badge as the remembered page. Its go word is
**start** on a listing with no tab and **show** otherwise; a press raises the
full-window takeover on the page the surface last showed while the listing
still carries that page (a followed window included), and on the slot's own
tab otherwise, while the sessions keep driving the same tabs underneath.

**The terminal segment raises the seat's terminal** (see
[terminal.md](./terminal.md)): show opens the full-window surface, hide lowers
it, and the row draws for every seat - on one no agent has opened, its button
is **start**, the person's own door; a seat whose read is refused draws the
note that says why instead.

**The files slip is the one mandatory segment** (the maintainer, 2026-10-17): every
seat has a tree - a thread's own worktree, the orchestrator's checkout - so it
draws for every seat with a record, where the tree row beside it keeps its
rule of staying away when nothing has moved. **That rule does not silence
the segment**: a repository event with no tree row to ride - a commit on a
clean default branch - draws a note-only line for the event's eight-second
window, a status rather than a control, and the segment is gone once it
clears. **The slip IS the door, with no panel**: a press opens the page
that reads the whole tree
(`/session/<org>/<project>/<label>/files`), reading `walk · files` for a
seat in a worktree of its own (the worktree's name, so the destination is
never a guess) and plain `files` for the project's checkout, with the
browser's own mark beside it and no count. No hover dialog, no panel -
there is nothing here but the way in.

**The processes row is the seat's running calls.** A call the model
backgrounded and a long foreground one the CLI is tracking while it runs
both draw, led by the CLI's own description and joined to the OS walk for
the memory and pid its command names. A foreground call settles with the
turn that ran it; a backgrounded one outlives its turn and leaves when the
CLI's own registry stops naming it.

**Every cell is a read, not a computation.** The schedules row keeps the
seat's own set - a cron names the seat that created it - and its
countdowns re-derive against the page's own clock, as the monitors' ages
do; the tasks row reads the project's slice of the board; the tree row is
the seat's own working tree, the worktree for a thread and the project's
directory for an orchestrator, and a thread an orchestrator pointed at a tree of its own is
named by that tree - `~/Projects/nazar` beside its project's siblings -
rather than described. A tree that could not be read says so rather than
drawing a blank. The account a row chips is on the rail's footer
beside what it is costing, not on the live row: a spend-billed key shows its day,
week, month, balance and cap, and a window-billed account shows its 5h and 7d
rows, each with its percent, the reset that lifts it, and `at limit` on the
window spending the plan.

**The engine stamp is the server's fact.** Beside the two build rows, the
footer names the non-default engine the seat's last launch resolved - `cli`
for the `claude` CLI, drawn as `CLI` - and draws no line for the built-in
`forge` engine. It is the seat's own value rather than the config's current
word: a running session keeps the binary it started on, and the stamp moves
when a `/new`, a `/resume` or a handoff starts the next occupant on a
different engine. A launch that never put a session on the seat can leave
no record behind, so no stamp is drawn; the seat's own failure row says
why. While the seat holds no record the line is absent too, so an unstarted
seat cannot read as running the CLI.

**The review row's panel is the review sets.** The filed rounds draw
oldest first with the latest at the bottom - the conversation's own
direction - each a summary line and a tally of its threads' states; under
it a thread collapses to its file, its line and its toned state, and a
click opens the commented code - the `excerpt` the server's thread row
carries, the branch hunks around the line it placed the anchor at, or the
lines captured with the comment when it carries none (an outdated or
commit-scoped thread, one numbered against another base, or one the read
placed with no window because it placed nothing in a branch hunk) - beside
the whole thread, its turns in order.

## The states the page can be in

The seat's column carries two stream states above its conversation: a
`Catching up with the server...` line while a version gap is answered with one
whole read (the record stays drawn under it), and an `N server updates for
the seat could not be read and were kept` line for frames this client cannot
place, held and said rather than dropped (rule 25). **A patch held while the
seat's first answer is in flight is not that line**: the answer on its way
carries it, and the column withholds the unread-update line while the store is
loading; a later version gap draws it beside the catching-up line.

**A pushed full record is adopted without asking the newest page.** A
`snapshot` carrying `push: "session"` or `push: "replacement"` answers no ask
and consumes no ask mark: the page adopts it as the server's current record,
seeds its patch base at the pushed version, resets its seat run to the pushed
epoch and count, and clears any refusal the seat held. A sessionless seat's
refused read stays subscribed, so when its session appears that push replaces
the refusal and draws the seat with no newest-page `more` or second
`subscribe`; a drawn seat whose occupant is swapped receives
`push: "replacement"` after the seal frame and before later numbered frames,
and the conversation swaps with it without asking the newest page. An empty
tail window a pushed record lands is still floor-waiting: it walks its floor
cursor with a below-floor `more before=<floor cursor>`, and the read wait
applies while that read is out. A push never triggers the missed-range
replay; a reconnect's fresh answer in the same epoch does, once. **A push that faults** sends an `error`
with `what: "snapshot_push"`, `seat` naming the seat and no `ask`: the seat's
column draws its refusal line, `This forge would not answer for the seat:
<why>`, and the seat's subscription watcher asks one fresh seat read - a
single one-shot read, which a hidden page (a page whose document is hidden -
a backgrounded tab, window or app) defers to its return (the visibility
change, page show or window focus that brings it back). The chat column on
the same page issues no newest-page read of its own while that subscription
is live. The refusal clears when that fresh answer or the next push lands;
never a timer.

- **A seat with a conversation**, which is the ordinary case.
- **Waking**: a seat nothing has started. Opening an orchestrator's page starts it,
  and a thread's seat with nothing behind it draws `not running` and the
  reason, because a thread is spawned by the orchestrator that owns it. A seat
  this client just closed is never asked: the roster landing it asleep is
  that close arriving, not a wake to start.
- **A seat whose session died**: the row carries the death with the reason
  it left, drawn with the failure mark, until the seat is shown - even
  after the seat is back up, when its lifecycle reads what it is now. The
  trace is spent by the seat being SHOWN, or by a prompt the reader themself
  sent; a subscription alone does not spend it, and neither does a cron's, a
  peer's or forge's own prompt. An opened
  orchestrator's page starts a died seat again the way a sleeping one is.
  **What stays parked**: a Failed row with no death behind it, which is a
  spawn that never came up - the reason line says which - and a seat
  waiting on sign-in, whose lifecycle is its own and is never woken. The
  recovery that brings a died seat back says so in the chat - the session
  resumed, or a new one under a new id.
- **A refused read**: the server turned the subscription down, and its own
  words are drawn. A seat read gets its one answer or its refusal; no client
  re-ask follows a slow answer or a quiet link. A refused conversation is
  re-asked by reopening the seat when nothing is in flight, by a retry control
  drawn when it draws no rows - zero turns, or held turns that fold to no rows
  (re-asking the refused read: the floor cursor - a below-floor read via the
  same cursor - for a zero-turn window above a floor or a rows window whose
  adopted floor cursor still owes its below-floor read, the refused older
  cursor when the refused read was older, and the newest page otherwise), by
  the
  reader's next scroll or pull only while it holds an older cursor or a
  newest-page trim cut stands (whose re-fetch asks the newest page with no
  cursor), or by a reconnect - never by a timer. A dropped connection
  reconnects and re-subscribes the shown seat itself.
- **A refused conversation that draws no rows**: a conversation drawing no rows
  under a standing refusal - zero turns, or held turns that fold to no rows -
  draws the refusal line `This forge would not answer for this conversation:
  <why>` at the column's foot with a **Retry** control beside it, rather than
  an empty list. A zero-turn refusal replaces the empty-state copy; held turns
  that fold to no rows still draw their `Nothing to show here` line beneath
  the refusal and Retry. The control asks the page again,
  re-asking the refused read: the floor cursor - a below-floor read via the
  same cursor (`more` with `before=<floor cursor>`) - for a zero-turn window
  carrying a cursor above a floor or a rows window whose adopted floor cursor
  still owes its below-floor read, the refused older cursor when the refused
  read was older, and the newest page otherwise. While that ask is in flight
  the button is disabled and the line gives way to a working status line
  (`Retrying…`, `role="status"`), so the standing refusal clears as the ask
  goes out and a repeated refusal lands as a new answer rather than reading as
  unchanged. Reopening the seat when nothing is in flight asks again too, and
  a reconnect re-subscribes the shown seat itself. The control keeps the 44px
  touch target on a coarse pointer like every other control. It is reachable
  from the keyboard: up from an empty composer lands on it when no queue stop
  is drawn, Tab leaves it, and Escape or down returns to the box.
- **A connection that dropped, or one that stopped answering**: the Svelte
  app shell (`client/src/shell/Shell.svelte`) computes the line from the page
  socket's status and hands it to this page's rail footer, where the build
  facts live, while the page keeps what it last read. A link whose status
  still says `open` while nothing at all has arrived past its own probe window
  is drawn as quiet: `No word from <address> for 2h - showing the last read`;
  the line clears as soon as frames are heard again.
- **A forge on another protocol**: `client/src/shell/Shell.svelte` reads the
  greeting over the page socket and hands the line to the same rail footer;
  the page behind it is live, and nothing is refused over a version.
- **An account the poller has not reported**: a window-billed account keeps
  its 5h and 7d rows with `-` for a window it has no reading for, and a
  project whose account chip has not resolved draws the account it declares -
  or `account` - with `usage not reported`. The footer never vanishes, so an
  absent snapshot cannot read as forge having no account.
- **An account at its limit**: the footer still names it and states both
  windows, because a rate-limited response is a reading rather than an
  absence. The account line says `rate limited` beside the name - the dot's
  colour alone cannot, and neither can the loading state, which reads ready
  (or bailed at boot) while the rotation holds the account out. The spent
  window says `at limit` beside its
  percent, in words as well as the amber, and each window states its own reset
  in the reader's clock - `resets 23:10`, or `resets Tue 09:00` when it is
  more than a day out; a reset the clock has passed states nothing, and its
  window stops claiming to be spent. A window the provider rejects below its
  cap is marked too: the count can be a request limit, not only a token one.
  The reading lives in memory only, so a relaunch falls back to the last
  successful probe - or `-` where there is none - until the account answers
  again.

**The band is where every narrative state speaks.** A seat coming up, the
first page still out (or an empty tail window's history below its floor still
to land), a command in flight, a compaction, a handoff and a thread's `not
running` all draw one line in the composer's band, with the same sweep and
only the text changing; the column draws none of them, and the composer's own
page describes that draw. The column keeps one thing for the read wait: a
send made before the page arrived is drawn there as the reader's own row, so
words already on their way are never invisible.

## The command palette

**Cmd+K's search overlay draws over the page**: the fleet grouped its own
way - the seats that want a person, the ones working, the ones asleep -
then forge's commands, then the doings - peek at the fleet, go home,
copy the session id and close this seat. The walk starts on the current
project's orchestrator, so Cmd+K then Enter lands there, and typing
filters across every group. A coarse pointer reaches the same palette
through the magnifier beside the chip; the drawing is
[web-session.html](./web-session.html).

**The palette wears the page's mic beside its search box.** The page's
chat surface owns a single dictation - one take, the composer's (the
terminal surface raised over it carries its own; [the composer page](./composer.md)
draws the take) - and the palette's mic drives that same take: the take's
card replaces the search box with the mic beside it, and the words land
in the query. That mic is press-only and opens no settings panel (the
composer's panel stays the page's one), so a press starts or stops the take
and a hold or Shift+Enter opens nothing. Closing the palette abandons a live
take and lets a submitted take's words fall into the composer's draft;
Escape cancels an in-flight palette take instead of closing the palette.

## The two widths

The page is checked at **1600** and at **430**, against the drawing beside
it. **The rail is a column by default**, remembered per device; the hover mode,
or a window below the width a column stops making sense at, gives the chip
instead: hovering summons the peek, Cmd+Left or the palette opens it to
stay, and Escape or Back closes it. On a coarse pointer a projects-pane door
beside the chip opens that same rail to stay, since a phone has neither
hover nor Cmd+Left; it stays away where the rail is already the column. At
430 the chat keeps its single column,
the facts row folds under `more`, and nothing overflows horizontally at
either width - save the ending row's own table, which scrolls in its own
door while it does not fit and stacks like any prose table below the 760px
container.

**Touch is the rule, not a fallback**, and this page is where it is held:
the client runs on Android, so every control a finger reaches takes a 44px
target under a coarse pointer, and the rail's close chip is the one
affordance hover uncovers - a touch screen keeps it shown and a keyboard
focus reveals it, so it is reachable either way.

**The system bars are the page's own edges.** The Android window draws
edge-to-edge, so the Android native host (`MainActivity.kt`) measures the
status bar and the gesture bar and writes the four lengths as `--safe-*` into
the page; the header row, the chat's foot and the summoned rail are each
padded by them. A tap in the status bar's band goes to the system before the
page sees it, so the chip, the rail's pane door and the palette's magnifier -
the touch door to the palette - have to sit clear of it.
