# The wire fixtures

The server's own test fixtures, copied so the pages type their props against
the shapes the server actually sends.

**They live at `client/src/dev/fixtures/`, not beside this file.** The
directory is `dev/` because the shipped app carries no fixture: the bytes are
read by `dev/fixture.ts` behind a DEV guard and by `dev/fixture.data.ts` for
tests, and `dev/fixture.test.ts` builds the app and fails if they reach the
bundle. What is here is the record, the types they are read through, and the
narrowing at the boundary.

## Where the copies came from

Taken from `busytools/forge` main at
`73b8751a45722bb22c8f79d2fef893b0810ef026`, where the socket landed, from
`crates/forge-server/tests/wire_fixtures/`:

- `home.json` is blob `2f9254a3a85b826ab837d960e53dddbffc8ae113`
- `session.json` is blob `8515aaac9fe02b158b625d93a11eb46b31f9612f`
- `board.json` is the board subject's own read (#2517); it has no blob from
  that commit because the subject did not exist there.

`home.json` and `session.json` have been re-synced since that commit. What
moved is below.

**The pin is `salvage.test.ts`, and it compares these files against the
server's own** - it reads `crates/forge-server/tests/wire_fixtures/` directly,
so a fixture the server reshapes and this side does not re-sync fails the
suite. The blobs above are the provenance rather than the check: a hash written
down beside a copy goes on matching when both are stale, which is what the
earlier form of the pin did, and a wire change on the server passed it
unnoticed.

The copies are byte-identical to those blobs, which is what a formatter run
would falsify: `src/dev/fixtures/*.json` is in `.prettierignore` for that
reason.

## What moved since the first copy

The first copy was taken while the server was still building the socket, and
these changed before it landed. Each is now drawn:

- **A project row is nested.** `projects[]` entries are
  `{project, work, would_bind, chip}` rather than a bare project, so the
  home's `where` cell, its `what` cell, the refusal line and the row's chip
  are all reachable. The per-row working tree is the one that mattered most:
  it was a per-row read the snapshot did not carry, so the branch and the
  changed count could not be drawn at all.
- **The board has a fixture of its own (#2517).** The home's project rows
  lost `rows`, `crons` and `connectors` to the `board` subject, and the
  home's `fleet[]` rows gained `rows`, the project's total the header sums.
- **`unseen` is a new top-level key** - the seats whose last turn finished
  while no client was showing them. It is the fact a late subscriber cannot
  reconstruct from the records, which is why it is carried rather than
  derived.
- **`forge_version` and `forge_version_short` are new**, and the header
  draws the short one as its labelled `server` build, beside the client's
  own `client` pair: the header states which forge is RUNNING, and the
  client is a different program.
- Also: `agents[]` briefly gained `peer` and `peer_failure_at` for the peer
  inflight counters, and both are gone again with them - the badge they fed
  is not drawn any more - while `dictate` gained `enabled` and `device`,
  the latter since gone.
- **A seat's own working tree crosses on its row.** `agents[]` gained
  `work`, the read of that seat's OWN directory - the worktree for a git
  thread, the project's path for the orchestrator - so a thread's row draws
  its own branch rather than its project's, which is what `ProjectWire.work`
  states and is the orchestrator's seat whatever row it lands on. `null` is
  a seat forge holds no directory for, and it draws the blank rather than
  borrowing one.
  The fixture's fleet puts no session in a worktree and its project directory
  is not there, so what it pins is the field and a tree reading `gone`;
  `a_threads_row_carries_its_own_tree_and_not_the_projects` pins the populated
  one, and `a_seat_with_no_directory_borrows_no_tree` pins the `null`.
- **A session's conversation crosses as TURNS.** `conversation` was
  `{messages, compaction_count}` and is `{turns, compaction_count}`, each turn
  carrying the key the server named it by and the messages it ran as - the
  same shape a `more` page answers with. A client folds turns, so frames with
  no boundaries were a conversation it could not fold at all. The grouping
  inside a turn stays the client's; only the boundary is the server's.

`rows` and `crons` are empty in the board fixture, so their element shapes
come from `crates/forge-server/src/transport/wire.rs` rather than from the
file. The fixture pins what it carries; the source pins the rest.

## The files that are not copies

**`session-load.json` and `board-by-width.json` are the exceptions to
everything above.** They are not the server's fixtures and `salvage.test.ts`
does not see them. `board-by-width.json` is the by-width page's board sample:
the shipped `Board` drawn from it needs a row in every state, which the
server's empty board fixture cannot carry, so the sample lives beside the
pinned copy and only `dev/BoardStates.svelte` reads it (behind the DEV guard,
with `dev/fixture.test.ts` keeping the marker out of the production bundle).
`session-load.json` is a
conversation taken off a real session, kept for the one test that measures what
an arriving frame costs the inspector. Two things about it are deliberate:

- **Its volume is REAL and its payloads are not.** The message count, the
  blocks inside each frame, the dispatch frames and the process tree are
  exactly what the session carried; the tool results and thinking text are cut
  to stubs, because the cost being measured is a function of counts. A fixture
  trimmed any other way would measure a conversation nobody had.
- **Identity is stubbed with the payloads.** The home paths the captured text
  carries are `<redacted-home>`, the wire baselines' own placeholder for one,
  and the model and provider every assistant frame names are
  `<redacted-model>` and `<redacted-provider>`. A counter reads none of them;
  a conversation column would.
- **`session_id` carries `TestOrg` rather than a session's uuid.** No client
  reads it off a frame, and `dev/fixture.test.ts` fails the build if the
  marker reaches the bundle - so the file has to carry the marker to be
  covered by that check at all.
- **A counter is the most it may serve.** The stubbing is safe because a
  counter reads no payload: it counts frames and reads a dispatch's tool name.
  Anything that draws the words - the conversation column - or that pays for
  the bytes on the way in, the socket's own `JSON.parse` included, would
  measure a conversation far smaller than the one this file claims to be.
  Take a fresh capture for those.
