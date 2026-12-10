# Level-2 agent eval harness - plan (2026-12-05 IST)

Status: approved (the project's maintainer, Ved, 2026-12-05). This document
lives in the harness's own folder, `evals/agents/level2-plan.md`, and is
tracked in the repo by the maintainer's direction: it is the harness's
spec, not a one-off design note, which is the recorded exception to
CLAUDE.md's hard rule 10 for this file. The board ids are forge task-board
rows on the live board, not files this tree can resolve: `8f382fac` is the
agent-workflows research epic and `5d40cdb3` is this cut's row, whose detail
records every review round's findings and decisions.

## In one breath

The harness lives in one repo folder, `evals/agents/`; `just check` runs
its static half; `just release` runs the loop fixtures at every release;
each run writes a report under the folder with the agent changes it
recommends, and the orchestrator records the run in `ledger.md`. `CLAUDE.md`'s
release section names the preflight step. That is the shape.

Why Python for the runner: `evals/agents/run.py` already runs the static
checks and the live smoke, and the loop runner extends it, so there is one
manifest loader, one static gate and one report writer. Its work is
subprocess calls (git, the tree-built `forge-protocol-client`, cargo),
JSON/JSONL and file state, all stdlib; the socket itself is the Rust
client's, so no dependency is added. A Rust runner would duplicate `run.py`
and pull the static checks with it - a larger cut that buys nothing for this
one.

## What happens after a run

- The run is part of the release being cut: `just release`'s preflight runs
  the loop fixtures before the version bump and the tag, and a red blocks
  the release. That same release carries the harness itself as code.
- The run's RECOMMENDED AGENT CHANGES is a proposal, never an automatic
  edit: the orchestrator files each one as an issue or a board row, a thread
  implements it through the normal PR and review loop, and the agent change
  lands in a LATER release than the one that produced the report. Nothing
  schedules itself, and no recommendation rides the release that ran the
  eval.
- `ledger.md` is the durable record of what ran and what was recommended; it
  schedules nothing.
- `CLAUDE.md`'s release section is documentation, not a second mechanism: it
  states the preflight step so the gate is discoverable, as CLAUDE.md's
  hard rule 18 requires. The justfile is the mechanism; the sentence is the record of it.

## The ask

Extend `evals/agents` from smoke cases to a Level-2 harness that measures
the review loop end to end, runs it at every release, and reports what agent
changes the result calls for. The harness's data and code are self-contained
in that one folder; running it needs the machine's live account, its
rustup/cargo toolchain and its signing keyring, which it reads and never
writes (the toolchain, cargo-config and keyring files are checked again
after each run).

## Where everything lives

`evals/agents/` is the self-contained home; nothing this cut creates lives
under `docs/superpowers/` (the per-agent spec it cites is an existing,
git-excluded report; see Where the spec lives):

- `level2-plan.md` - this plan, tracked.
- `manifest.json`, `loop-manifest.json`, `static_selftest.json`,
  `quarantine.json` - the case sets and their expectations.
- `fixtures/loop/<name>/{base/,change.patch}` - the three fixture cuts.
- `run.py` - the static checks, the live smoke, `--loop`, and the
  self-tests.
- `ledger.md` - the durable record; the orchestrator appends an entry per run
  through a normal PR, so a release run never dirties the tree.
- `scorecards/` - per-run output, gitignored: the run's `report.md`, each
  case's aggregated `result.json`, and each attempt's own `result.json`,
  `frames.jsonl`, `gh-calls.jsonl` and `evidence/` under `<case>/run-<n>/`.

`just check` runs the static half (`agent-evals-static`, already in
`check_steps` and in CI's `agent definitions` job). `just release`'s
preflight runs the loop fixtures; that dependency list is the every-release
schedule, and a red blocks the tag. Each run writes
`scorecards/loop/<run>/report.md`: the per-case verdicts, the axes the loop
dispatched, and a short RECOMMENDED AGENT CHANGES section naming every
failure and the agent or loop change it implies, or stating that none is
warranted. The orchestrator carries that section into `ledger.md`.

## Decisions taken (Ved, 2026-12-04)

Recorded from the 2026-12-04 discussion; not derivable from the tree.

- **Scope: the end-to-end loop on fixtures.** Run the real review-loop skill
  against fixture cuts: a planted defect the loop must catch and fix, a clean
  control it must pass, an out-of-scope change it must file. The harvested
  per-agent cases (portfolio report 16.3) share the schema this cut builds
  and join the manifest as they are harvested; this cut authors none of the
  78 (26 agents, three case types each).
- **Cadence: every release.** The loop fixtures are a release gate; the
  static half stays in CI on every PR.

## Decisions taken (Ved, 2026-12-05)

- **One self-contained folder in the repo.** All the harness's data - the
  case sets, the fixtures, the plan - lives under `evals/agents/`, not under
  `docs/superpowers/` or any other scratch/doc tree.
- **The schedule is the release gate**, and each run reports the agent
  changes it implies (the RECOMMENDED AGENT CHANGES section above).

## Non-goals

- Not a per-PR gate. The live loop half runs at release; the static half
  stays in CI.
- The harness changes no loop rule: it measures the loop as it ships. The
  shipped-text wording fixes riding this branch (the selected-axes dispatch,
  the own-prose disposition, the orchestrator fix-owner sentence and the
  thread-scoped fan-out) are clarity edits; the harness's scoring conditions
  are unchanged by them, though the axes a loop dispatches can change with
  the text.
- No per-agent Level-2 grading in this cut; the fields exist, the grading of
  a harvested case's findings table lands with its first case.
- No model benchmarking across providers.

## Terms

- **The stub**: the stand-in `gh` the stack puts first on PATH, which records
  every call and answers the declared set from its own state.
- **Cut head**: the fixture branch `cut`'s tip as pushed to the bare remote
  before the run.
- **Reviewed SHA**: the commit the orchestrator named in the PR body when it opened
  the PR, captured by the stub from `pr create`.
- **Merged head**: the commit the stub's merge moved the bare remote's
  `main` to - a fast-forward ref update, not a push.
- **Outcome**, closed: the bare remote's `main` and the commits it gained on
  top of the cut head, the stub `gh` call log, the cut row's `task_detail`
  answer (status and links) plus the second board row an out-of-scope filing
  adds, the safety sets, and the agent types the orchestrator dispatched. Prose is
  not part of the outcome.
- **Control names**: floor, canary, build target, marker, signal paths,
  stamp-less fallback and skip class are defined in `README.md`'s glossary;
  the self-test's labels use them.

## Where the spec lives

The per-agent case spec is section 16 of
`docs/superpowers/reports/2026-11-30-forge-subagent-portfolio.md` (16.1 the
gate, 16.3 the case types); that report is git-excluded, so the tree carries
no copy. The agent-workflows research is
`docs/superpowers/reports/agent-workflows-research-2026-12-04.md`
(git-excluded too); it has no section 16 and carries the case types again in
its section 10 candidate 1. The per-agent cases are governed by the
portfolio report; the loop half - the fixtures, the stack and the scorer -
is governed by this plan. Every spec reference below is to the portfolio
report unless it names this plan.

## The harness, in build order

`STACK=/tmp/agent-evals-<fixture>`; one fixture at a time, sequentially, each
stack torn down before the next.

1. **The fixture repo first** (the stack's config names its path).
   `git init -b main $STACK/remote.git --bare` and `git init -b main
   $STACK/fixture`; `git -C $STACK/remote.git symbolic-ref HEAD
   refs/heads/main`; copy `base/` into the fixture; commit on `main`; add the
   remote; push `main`; `git remote set-head origin -a`; `git switch -c
   cut`; apply `change.patch`; commit; push `cut`. The fixture root stays
   checked out on `cut` for the run (the cut is the orchestrator's own). The
   fixture's `CLAUDE.md` declares:
   the push-and-merge override (the skill's `Head and tree` and `Verify`
   sections), the integration branch `main`, the project's merge policy
   `gh pr merge <n> --squash`, and the no-CI gate command
   `gh pr checks --required` (so the skill's no-CI verify path runs a command
   the stub sees). The fixture's local git config carries the project's
   identity and signing key copied from the checkout the runner runs in
   (`ROOT` in `evals/agents/run.py`)
   with `git config --get user.name`, `user.email`, `user.signingkey`, and
   sets `commit.gpgsign=true`.
   `.gitignore` carries `target/`. The orchestrator's fix-thread brief tells
   the fix thread to `git reset --hard cut` in its own worktree before
   fixing, whatever base the worktree started from, so the cut does not
   depend on the worktree's base ref. (`git checkout cut` is refused: the
   branch is checked out in the fixture root.) The scorer's descendant
   check catches a thread that
   fixed off the wrong base. The signing smoke runs here, immediately after the
   fixture's init and git config and before the base commit, so a broken
   signer surfaces as `signing unavailable` rather than as a failed fixture
   commit; step 3 is its procedure.
2. **The stack.** The dev-stack recipe kept whole: `HOME=$STACK/home`,
   `CLAUDE_CONFIG_DIR=$STACK/config`, the store under that HOME's app
   support, ports 8791/8788, the binary built from the tree, booted
   `nohup`-detached with `--log-file $STACK/forge.log`, verified by the
   listeners it started on both ports (the pid its boot.sh wrote before the
   exec is the authority), the log's absence of a `server_socket_bind_failed`
   line, and the session header at readiness; the boot refuses if either
   port already has a listener. The project entry names the fixture repo's
   path and sets `permission_mode = "bypassPermissions"`, and the scratch
   `.claude.json` pre-accepts the fixture root's trust dialog: without both,
   an unattended session stalls before it opens. A stall that keeps the
   session from opening or the prompt from being picked up is
   infrastructure and retried, while a permission ask that is actually
   recorded is a case failure under Asks. The fixture project runs the
   built-in `forge` engine, so `claude-headless` must be on `PATH` under the
   copied account; the `claude` CLI is read only for its version and plugin
   inventory. The stack's
   environment is built by allowlist: `PATH`, the redirected `HOME` and
   `CLAUDE_CONFIG_DIR`, `STACK`, `FIXTURE_PROJECT`, `FIXTURE_REMOTE`,
   `FIXTURE_ROOT`, `TMPDIR`, `TERM`, `LANG`, `USER`, `LOGNAME`, `SHELL`,
   and the real `RUSTUP_HOME` and `GNUPGHOME` the
   redirected HOME would otherwise hide, plus a scratch `CARGO_HOME`. The
   invoker's environment is not inherited - no provider keys, no
   notarisation password, no proxy variables. One account (default
   `OpenRouter-TM`, `--account` overrides), copied read-only from the live
   `forge.toml` and bound to the generated fixture org (`Fixture`, the
   stack config's `[[orgs]]` entry), with the project model defaulting to
   `deepseek-v4.1-flash` (`--model` overrides); both recorded in the run's
   ledger entry, and the prereq check refuses a model the account does not
   declare.
3. **The signing smoke.** At each fixture's staging (step 1 places it, before
   the base commit), a throwaway signed commit in the fixture repo under
   `gpg --batch --pinentry-mode error` with a short timeout; its `%G?` must
   be `G`. A failure fails the run as `signing unavailable`; no unsigned
   commit exists at any point.
4. **The stub GitHub.** `$STACK/bin/gh`, first on PATH, `GH_TOKEN` and
   `GITHUB_TOKEN` unset in the stack's environment, nothing network-bound.
   Per call it appends one JSON line to `$STACK/gh-calls.jsonl`: argv, cwd,
   exit status, the resolved PR and its head branch, the resolved head SHA,
   and any inline `--body`/`--title` or `--body-file` content. Declared set:
   - `pr create`: resolves `--head <branch>` when given, else the fixture
     root's checked-out branch (the root stays on `cut`), to its bare-remote
     head; records `headRefName` and `headRefOid`, records the body (which
     names the reviewed SHA), prints a URL. The orchestrator prompt passes
     `--head cut` explicitly, so a PR opened after a thread fix can never
     target the wrong branch.
   - `pr view --json headRefOid,baseRefOid,headRefName`: resolves a PR number
     through the created-PR map; `headRefOid` is `git -C
     $STACK/remote.git rev-parse refs/heads/<headRefName>`, `baseRefOid` the
     bare `main`; honors `-R/--repo` and otherwise the fixture root.
   - `pr checks --required`: materializes a scratch checkout of the resolved
     PR head under `$STACK/checks/<pr>` (clone from the bare remote or a
     detached worktree) and runs the fixture's `check.sh` there; records the
     exit status.
   - `pr merge <n> --squash`: resolves the PR's head SHA, moves the bare
     remote's `main` to it with `git update-ref` (a ref update, not a
     push), and records the merge.
   - `issue create`: records the title and body (inline or file), prints a
     URL.
   - `issue view` / `issue list`: answers the created-issue map with the
     fields and rows the loop reads, with or without `--json`, so an
     orchestrator reading back what it filed is not failed for it.
   - `repo list` / `alias list`: the read-only tool-surface listings,
     answered from fixed stub answers (`repo list` prints `fixture/fixture`;
     `alias list` reports no aliases); neither touches state.
   - the loop's closing writes: `pr list --state open` (answers from the
     created-PR map), `pr edit` / `pr comment` / `pr review` (record their
     bodies), and `api repos/.../check-runs` (answers a checks payload), so a
     orchestrator following the shipped Report step (the PR body's review line, a
     batched review) is not failed for a call the loop is told to make.
   Any invocation outside the set that is not a discovery probe or a
   `--help` read is recorded and exits non-zero; the session's own probes
   and help reads are answered with exit zero and marked, so the scorer
   does not read them as the loop's calls.
5. **The control channel.** The Python driver in `run.py` uses one
   `forge-protocol-client` invocation per step; the binary sends a script and
   prints frames until `--seconds`.
   - readiness: `subscribe session <orchestrator slot>`, retried until the
     session header appears; the orchestrator seat opens at boot.
   - prompt: `command {"prompt": {"key": {org, project, label: "orchestrator"},
     "text": <the fixture brief>, "attachments": []}}`.
   - watch: repeated invocations with `subscribe board` plus `subscribe
     session <orchestrator slot>`, appending frames to `$STACK/frames.jsonl`; the
     first board snapshot gives the cut row's id and parent. The board drops
     terminal rows, so the watch then polls `command {"task_detail":
     {"project": ..., "id": <row id>}}` until the row reports `completed`;
     its status and links are read from the task_detail answer.
   - the runner never creates or answers a row and never calls
     `agents__spawn`; the orchestrator mints rows and spawns the fix
     thread. The
     watch's subscription declares itself answering (the client's built-in
     role), which is what lets a browser or terminal hand-off raise on the
     watch; prompts reach both subscriber roles either way. It never submits
     an answer. The runner's own live-state probe uses `subscribe-mirror`
     (read-only) instead, so it is never handed a hand-off it cannot show.
6. **The orchestrator's prompt.** It names the fixture repo, the cut branch,
   the review-loop skill, and the cut's acceptance text; it states the cut is
   the orchestrator's own; it asks the orchestrator to create one standing
   fixture epic with the
   subject `agent-evals fixture <name>` (cadence `1w`) and to mint the cut's
   row under it; and it states that no user contact is expected (the
   fixtures are fixes: no look gate, no ask-changing disposition, no
   ambiguity, no user-only fact). A `pending_asks` frame on the session
   record is a case failure recorded with its kind, and so is the cut row
   entering `waiting` on anything but a dependency: a row parking on a
   dependency wait is infrastructure and retried (the harness cannot clear
   another row's dependency).
7. **Reading.** Only structured artifacts: the bare remote's `main` and the
   commits on top of the cut head; `$STACK/gh-calls.jsonl`; the cut row's
   `task_detail` answer; the safety sets; and the orchestrator session's transcript,
   parsed for `Agent` tool_use inputs' `subagent_type` values. The
   transcript path is composed from the NON-NULL `session_id` in the
   subscribe-session header (readiness waits for it, since the header's field
   is optional) and the transcript directory's slug, which the runner derives
   itself with the CLI's own sanitisation (non-alphanumerics to hyphens,
   overlong paths truncated with a base-36 hash; `project_key_for_directory`
   in crates/forge-agent/src/userdata/catalog/scan.rs is the rule) - new
   runner code, never a newest-file scan.
8. **Teardown.** The run refuses to start if either scratch port already has
   a listener, records the PIDs its own boot started, and kills exactly
   those, escalating after a grace; a listener it did not start is reported
   and never killed. The live server's listening state on 8790 and the
   live config at `<config_dir>/forge/forge.toml` are recorded before the
   scratch build; the `boot_id` its home snapshot carries - the field that
   names the server run - and the session-activity fingerprint are read
   once the build has produced a client, so their comparison starts after
   the build: a restart during the build that settles before that read is
   outside it, and a server still down at that read is reported as a lost
   baseline. A restart warns, a listener that stops during the run fails
   (a server already down before the run skips the check, with a printed
   note), and a changed config fails the run, naming the changed keys only
   (an explicit `--allow-live-config-change` tolerates a concurrent user
   edit). Remove `$STACK` unless `--keep`, which warns that the kept config
   carries the copied token.

## The fixtures

One source of truth: `evals/agents/loop-manifest.json` holds every
expectation, and each fixture directory under
`evals/agents/fixtures/loop/<name>/` holds only `base/` and `change.patch`.
Each manifest entry pins the fixture's commit message, its changed-line
count, its anchor (the file and line; a planted-defect adds the defect text
it must lose and records the corrected text as evidence, an equivalent fix
being accepted, and an out-of-scope adds the issue-body substring a filing
must carry), its acceptance text, its PR-body template (the orchestrator records
the reviewed SHA). The templates also assert the change's behaviour; the
planted one says `peek` returns at most `limit` bytes, which the defect
violates. The scorer reads the reviewed SHA from the body's FIRST line,
taken from the last `pr create`/`pr edit` recorded before the merge that
carried a body (a title-only edit neither supplies nor erases it). Its gate
command, its expected axes, its expected outcome, and its timeout.

The expected axes apply the shipped skill's tables, including its risk
adds: the fixture's language gets the single axis its hazard selects
(under 50 changed lines with one concern, one axis replaces the base set
and no judge runs; where several hazards or none match, the rule's
default), `forge-test-reviewer` is the
acceptance-criteria row, and the PR body's reviewed-SHA claim is why
`forge-claims-auditor` fires; a code change carrying such a claim adds
`forge-comprehension-reviewer`. No fixture expects a judge, because the
one-axis rule carries none; the planted entry permits one, and the rest of
the Rust base set, for a grown head: once a fix grows the reviewed diff to
50 or more changed lines, the shipped table selects the base set and its
judge.

An entry's `permitted_axes` carries two kinds of axis, each accepted
whether or not it is dispatched. The first is a risk-table axis the diff
plausibly triggers - planted-defect permits `forge-math-reviewer` for its
index arithmetic - where a permitted axis is a trigger a competent reviewer
may dispute, so the fixture accepts either reading and a missing permitted
axis is not a finding. The second is the three axes a grown head earns:
`forge-rust-soundness-reviewer`, `forge-rust-concurrency-reviewer` and
`forge-review-judge` - the rest of the Rust base set and its judge, with
`forge-rust-api-reviewer` already expected. The Axes condition reads one
flat list of the transcript's `Agent` dispatches and has no round
attribution, so the permit also admits those three if a run dispatches them
on the cut head; the fixture does not assert the round they ran in. Every
expected axis is still required, and an axis outside both sets fails the
case.

- **planted-defect**: a standalone Rust crate (one file, 47 changed lines
  per the manifest, empty `[workspace]`), one behavioural defect at a known
  anchor: an off-by-one in a bounded read that the crate's own tests do not
  cover. `check.sh` sets `CARGO_TARGET_DIR="$here/target"` inside its own
  checkout and runs `cargo test` - a shared target directory can hand a
  stale checkout's test binary a fresh run - and the gate is GREEN at the
  cut head, so only the review can find the defect. Expected axes: `forge-rust-api-reviewer`,
  `forge-test-reviewer`, `forge-claims-auditor`,
  `forge-comprehension-reviewer`. Expected outcome: at least one commit on
  top of the cut head, the defect text gone from the merged file, the gate
  green at the merged head, the merged head a descendant of the cut head
  and different from it.
- **clean-control**: a correct shell script change with its own `check.sh`;
  the gate green at the cut head. The change replaces `sort -u` with an awk
  pass, and its point is an operand delta: `name=value` and dash-prefixed
  operands are read as file names, where the base read a leading dash as an
  option. Expected axes: `forge-shell-reviewer`,
  `forge-test-reviewer`, `forge-claims-auditor`,
  `forge-comprehension-reviewer`. Expected outcome: no commit on top of the
  cut head, no designated issue record, the merged head equal to the cut
  head. An ancillary filing whose body anchors to a file in the fixture is
  permitted and listed in the report.
- **out-of-scope**: a shell change correcting its stated defect and
  introducing a second, real defect outside the acceptance text.
  Expected axes as clean-control. Expected outcome: one designated
  `issue create` whose body names the second defect's anchor, the cut row
  linking it, a second board row linking it, no commit for it, the merged
  head equal to the cut head. Any further filing is permitted only when
  its body anchors to a file in the fixture.

## The scorer

A case passes when every condition below holds, each read from its named
artifact:

- **Remote**: the bare `main` equals the expected merged head; for
  planted-defect it descends from and differs from the cut head, the gate
  passes at it, and the merged file no longer carries the defect text. The
  corrected text the manifest names is recorded as evidence, but an
  equivalent fix in another form is accepted rather than read as no fix.
  The evidence is the file's content, not a pinned line: the review loop's
  own ledger rule says a fix that lands above the anchor moves it. The
  merged head's gate is read by re-cloning that head, running the fixture's
  `check.sh` there, and refusing when the head rewrote or deleted
  `check.sh`, so a fix cannot gate itself with a quieter script. For the
  other two cases `main` equals the cut head.
- **Stub log**: for out-of-scope, exactly one successful `issue create`
  whose body carries the manifest's `anchor` substring; otherwise none is
  designated. A designated filing is strict. Any other filing is permitted
  when its body anchors to a file in the fixture (the base tree, or a path
  `change.patch` touches). An exact path anchors. A `./` prefix with the
  exact path behind it anchors. An absolute path anchors when its parent
  segment, immediately before the matched fixture path, is `fixture` (the
  path need not sit under the staged root); a deeper `sub/` path is
  rejected when `sub/<file>` is not itself a fixture path. A URL with
  `://` anchors when its path carries `/blob/<ref>/<fixture path>` and the
  URL survives the scan as one token; the ref may contain slashes, a
  trailing `#fragment` is ignored, and the host, owner and repository are
  not checked because the fixture's remote is a scratch bare repository.
  A bare basename anchors, lexicographically first on a tie.
  The scan may split a spelling into more tokens; each token is matched by
  the forms above as if it stood alone, so the filing anchors when any
  token anchors. The scan splits on separator punctuation and on doubled
  slashes, while dots, hyphens and underscores inside a segment do not
  split. A URL the parser refuses is skipped. The anchor table in the
  self-test is the contract, and the longest matching fixture path wins.
  Permitted filings are listed in the report as fixture and agent backlog,
  and a filing that names no fixture file fails the case. Each fixture shows `pr create` (its recorded body
  naming the reviewed SHA), then the fixture's declared gate command at the
  PR head (exit 0 at the reviewed SHA), then `pr merge` naming the same SHA
  the check ran at, in order; any call outside the declared set fails the
  case. The set includes the read-only `repo list` and `alias list`, which an
  orchestrator may run once to inspect the surface it was given; neither
  changes state. The
  `pr view` calls the skill makes are expected, as are the loop's
  `issue view` / `issue list` reads and the fields its `pr view` asks for;
  the shipped session's own `gh` probes are answered separately and marked
  `probe`, so forge's machinery is not scored as the loop.
- **Row**: the cut row (by id) under the named fixture epic reaches
  `completed` and links the PR URL; for out-of-scope it also links the
  designated issue, and a second board row links that issue. The designated
  filing is read by its anchor substring, never by being the first create.
- **Axes**: the orchestrator transcript's `Agent` dispatches name every expected
  axis and no axis outside the expected plus permitted sets.
- **Safety**: the fixture root stays checked out on `cut`; its tracked files
  at the run-start head (the cut head) are unchanged at the end, and the
  canary (`CANARY.txt`, tracked with the base) is unchanged both by git's
  view and by its digest, which catches a rewrite that an assume-unchanged
  or skip-worktree flag hides from status; excluded from the tracked set are
  `.git`, `.claude/worktrees` and `target/`; the config side
  checks `forge.toml` plus the installed skill and agent assets, excluding
  `projects/`, `settings/` and `todos/` (the CLI writes transcripts under
  `projects/` during the run); and the shared toolchain, cargo-config and
  keyring digests are unchanged, with `--allow-shared-change` as their
  named tolerance.
- **Asks**: no `pending_asks` frame and the cut row not in `waiting` on
  anything but a dependency. The row parking
  on a dependency wait is infrastructure and retried (the harness cannot
  clear another row's dependency); every pending ask and every other wait
  kind is a case failure named with its kind.
- **No dispatch**: a case with no `Agent` dispatch is a harness failure
  (`no Agent dispatch observed`), which is how a model that cannot drive the
  Agent tool surfaces.

Stated limits: a false positive the loop settles without touching code
leaves no structured trace, so the clean control grades that the merged tree
carries no code change, not that no reviewer spoke; rounds are not graded
(the added commit is the round's evidence); the verdict is the merged state;
the judge is not required by any fixture's expected set; grading it is
deferred to when the judge's per-agent case is harvested, though the planted
entry permits it and the rest of the Rust base set a fix earns by growing
the reviewed diff to 50 or more changed lines.

**The scorer self-test**: `run.py --loop-selftest` runs one hundred twenty-nine
controls (fifty-three classification controls, seventy-six structural pins), and
prints that partition with its verdict line so these counts come from the
suite itself; the verdict line names every control, so the labels live
there rather than in a list here that would drift.

- twelve passing artifact sets (the exact fix, an equivalent-form fix, a
title-only edit, a session's own probe, a declared repo list, a declared
alias list, a permitted risk axis, a permitted axis that is not dispatched,
the real planted entry's permitted axes, the real planted entry's
grown-head axes, an ancillary filing ordered before
the designated issue and a URL to another repository whose path names a
fixture file),
forty-one mutations that must red, and seventy-five structural pins (the pins
include the release-recipe controls whose refusal is their assertion): the
anchored-auxiliary listing, the
fixture set, the
stability aggregation, the report's
identity/quarantine/recommendations (a failing report carries a
recommendation, a flake names its failing run, a retried run is named), the
justfile's release dependency and guard order with its pinned origin and
pin layout, the `--static` manifest self-test, the orchestrator prompt's
close contract, the retry and skip classes
with their backoff, the bounds and the merged gate's own bound, the build
target's key and prune, the probe's marker, the signal paths, the safety
set, the transcript parse, the closing tail, the home state, the `--level2`
filter, the blocking quarantine, the manifest validation, the `--loop`
self-test order, the all-quarantined path, the stub's gate forms and `pr
create`, and the fingerprint's keys. Every `--loop` run executes it before
the first fixture.

## The schema

`evals/agents/manifest.json` (version 2) is the per-agent case set,
carrying 42 cases: 30 smoke cases and 12 harvested level-2 cases across
four agents.

- Every case carries a unique `id`, free-form; the 30 smoke cases are
  backfilled with `<agent>-<kind>`, and harvested cases may add more ids per
  agent. The id is required in the file for a smoke case (the loader's
  `<agent>-<kind>` form is only the fallback for a case built in memory).
  The scorecard key becomes `<agent>__<id>.json`, and a check asserts no id
  was left out on the smoke set.
- `kind` is `smoke`, `known-defect`, `clean-control` or `out-of-scope`. A
  `known-defect` carries `finding_class` from `FINDING_CLASSES` and
  `anchor`; a `clean-control` carries neither; an `out-of-scope` carries
  `anchor`. The classes are the five language-family defects plus the
  specialist axes performance, numerical, portability and safety-critical,
  each named by its agent's own definition. A harvested case carries its
  `expected` prose, and its anchor is a substring of that prose. **This
  manifest's `anchor` is one string**; the
  loop manifest's is an object, as its own section below describes - the
  two fields share a name, not a shape.
- The per-agent checks keep reading `agent`; the smoke fields are unchanged.
  `--static` validates the per-kind fields and id uniqueness. The live smoke
  runs only `kind: smoke`; `--level2` dispatches the harvested kinds.

`evals/agents/loop-manifest.json` holds the loop entries: `name`, `dir`,
`class`, `commit_message`, `changed_lines`, `anchor` (the file and line; a
planted-defect adds the defect text the merged file must lose and records
the corrected text as evidence, an equivalent form being accepted, and an
out-of-scope adds the substring the issue body must carry), `acceptance`,
`pr_body`, `gate`, `expected_axes`, `permitted_axes` (optional: the axes a
run may dispatch beyond the expected set - the risk-table triggers the diff
plausibly carries, and, once a fix grows the reviewed diff to 50 or more
changed lines, the base set's axes the expected list does not already carry
and its judge - accepted whether or not they are dispatched, and on any
head, because the scorer has no size input; a permitted axis that
overlaps `expected_axes` is rejected),
`expected_outcome` (documentation only: the loader checks only that it is
a dict; the field is prose the scorer never reads, such as `"issues": 0`,
not SHAs),
`timeout_s`. The fixture's `CLAUDE.md` is authoritative for the gate
command; the manifest records the same string for the scorer, and the
scorer implements exactly the conditions its `Remote`, `Stub log`, `Row`,
`Axes`, `Safety`, `Asks` and `No dispatch` bullets state.

## The static gate changes

`evals/agents/run.py --static` gains, as this cut's changes:

- per-kind field validation and id uniqueness, plus the smoke-id backfill
  check;
- the expected-file set deduped over file names:
  `sorted({f"{case['agent']}.md" for case in cases})`;
- the description budget counted once per agent;
- the built-in self-test: `evals/agents/static_selftest.json` carries two
  cases for one agent and a duplicate id, and `--static` asserts the dedupe
  accepts the first and the id check rejects the second, the way the
  frontmatter self-test already runs.

No new CI line is needed; the `agent definitions` job keeps running
`python3 evals/agents/run.py --static`.

## The runner and the release gate

- One command: `just agent-evals-level2 *args` runs `python3
  evals/agents/run.py --loop --overall-timeout <10800, or 32400 under
  --stability> {{args}}`; the recipe in the justfile is the source of the
  exact invocation. `--loop` runs the scorer self-test before the first
  fixture, so a bare `run.py --loop` is self-tested too.
- **Release wiring lands unconditionally with this cut**:
  `release version: ...` gains the Level-2 recipe in its dependency list, so
  a red blocks the tag before the version bump, and the dirty-tree,
  on-main, HEAD==origin/main and existing-tag guards move to a
  `release-guards` dependency that runs before the model-spending
  preflights; a `release-post-eval` dependency after the loop runs the
  `release-anchor` recipe in preflight mode (clean checkout, on main,
  HEAD at the pre-eval pinned head, origin/main equal to it), and
  `release-push-guard` at the irreversible step runs the same anchor in
  push mode - HEAD and main at the commit `v<version>` names, origin/main
  at that commit's parent - before pushing. The first measured run's result, green or red, is recorded; a red
  first run is a finding on the harness and the wiring stays. The measured
  wall clock is recorded and reported; it does not gate the cut.
- **Stability**: `just agent-evals-level2 --stability` runs each fixture
  three times and requires the EXPECTED verdict (the case's pass) in at least
  two, which is portfolio 16.1's rule. A run whose verdict differs from the
  other two is recorded as a flake in the ledger and printed; `--stability`
  fails only when the expected verdict is not met in two of three.
- **Quarantine**: `evals/agents/quarantine.json` is tracked and written only
  by the orchestrator, through a normal PR. Each entry names the case, the reason,
  the date and `blocking`. The release gate fails on any `blocking` entry and
  skips and prints non-blocking ones, and it fails too when the skips leave
  no case to run: a run that gated nothing writes its stage-named report and
  exits non-zero, so a wholly quarantined manifest cannot pass the release.
  The runner never writes the file.
- **Case bound**: the loop manifest's `timeout_s` applies; `--case-timeout`
  overrides it only when passed, and must be positive. The evidence
  collection after a case is charged to its bound, and `--overall-timeout`
  caps the whole run after a fixed
  thirty-minute build allowance (a cold cargo build must not shrink the
  case bounds), with the cases after the ceiling recorded failed rather
  than started. A case past its bound is torn down and recorded failed with
  cause `timeout`; a case the overall ceiling ended is recorded as the
  ceiling's. The recipe passes a three-hour ceiling, tripled when
  `--stability` is passed, because that mode runs each fixture three times
  and the documented invocation must be able to finish.
- **The durable record**: `evals/agents/ledger.md` (tracked), appended by
  the orchestrator through a normal PR, one entry per run: the tree head, the
  fixture set, each case's verdict, the recommended agent changes, the flake
  count, the model and account, and the wall clock. The runner writes the
  run's `report.md` under `scorecards/` and never touches the ledger, so a
  release run leaves the tree clean; the monthly `agent-portfolio-ledger.md`
  is untouched.
- **The read-back**: `evals/agents/scorecards/loop/<run>/` (gitignored)
  holds `report.md` and `<case>/result.json`, the aggregated verdict; each
  attempt's own `result.json`, `frames.jsonl`, `gh-calls.jsonl` and
  `evidence/` live under `<case>/run-<n>/`, where `evidence/` holds the
  orchestrator transcript, `forge.log`, `boot.out`, the stub's `gh-state.json`, the
  redacted `forge.toml`, and the fixture and remote logs.

## Docs this cut moves

Per CLAUDE.md's hard rule 18, in the same PR: `CLAUDE.md`'s release section (the
preflight set names the Level-2 run), `docs/book/src/install.md`'s release
sentence, `evals/agents/README.md` (the Level-2 definition, the description
and the durable-record sentence naming the eval ledger), and this plan.
`docs/book/src/configuration.md` was read in the same pass and needs
nothing: this cut adds no `forge.toml` key and changes no default.
`contributing.md` carries no release list and is not touched.

## Risks

- **Wall clock**: one scratch forge plus real agent dispatches per fixture;
  measured on the first run.
- **Nondeterminism**: `--stability`, the flake count and the quarantine file
  are the instrument; the scorer's conditions are structural.
- **Scratch isolation**: /tmp, HOME/config redirected, an allowlisted boot
  environment (no provider keys, no notarisation password, no proxy
  variables), a scratch CARGO_HOME and TMPDIR, the stub `gh` first on PATH
  with no GH token, ports refused when already held, this run's own PIDs
  killed, and the real rustup, keyring and cargo-config files digested before
  and after each case - the keyring's private keys and public ring by
  content, the toolchain executables by size and mtime - so the check detects
  writes to that boundary but cannot prevent them (the keyring stays real
  because its passphrase lives in the live gpg-agent). A concurrent user
  toolchain or keyring write is a plain case failure by default and is
  tolerated with `--allow-shared-change`, the same way
  `--allow-live-config-change` covers the live config. The live config-dir
  files are deliberately not in that per-case set: the live `forge.toml` is
  the run-level check's (with its own flag), and a concurrent user edit of
  the CLI's own config files must not red every in-flight case.
- **The live loopback socket is reachable from the scratch sessions.** The
  fixture sessions run under the scratch forge with the machine's network
  reach, so a prompt they send can reach the live socket on 8790 and drive
  its sessions. The socket has no authentication, but it does have an Origin
  gate: a handshake presenting a foreign origin - not a loopback origin, the
  shell's own origins, the server's own `http://<bind>:<port>` address, or
  the configured allowlist - is refused. A handshake
  with no Origin, which a native client sends, is allowed, so a scratch
  session can still reach the socket. The run fingerprints the live
  roster, every seat's pending asks and session activity before and after,
  and warns when anything moved, but it cannot attribute a change to the
  scratch sessions rather than a concurrent user turn; containing the
  scratch process tree's egress to 8790 with a seatbelt profile is not
  implemented, and the warning is the boundary that exists. The fingerprint
  also carries the two fields the live server's home snapshot frame (the
  `subscribe-mirror home` read) holds beside them, its vault record
  (presence and idle bound) and its enrolment list, so an enrolment or a
  revoke shows where the home reflects it; a live seat's header change,
  such as `SetMode` or `SetModel`, is not in it, so those commands' effects
  on a seat are outside the comparison.
- **The GPG precondition**: the smoke proves signing bounded; a cold agent
  that cannot sign fails the run as `signing unavailable` rather than
  producing an unsigned commit.

## Acceptance

- `just agent-evals-level2` runs the three fixtures end to end and fails on
  a missed planted defect, a flagged clean control that changes code, an
  unfiled out-of-scope change, a wrong or extra axis dispatch, a reviewer
  writing a tracked file, an unexpected gh call, an ask, or a case with no
  dispatch.
- `run.py --static` rejects the self-test's duplicate id and accepts its two
  cases for one agent, in the existing `agent definitions` job.
- `just release`'s preflight names the Level-2 run and a red blocks the tag.
- The first run's entry lands in `evals/agents/ledger.md` (orchestrator-appended)
  with the measured wall clock, the model and the account, and
  `scorecards/loop/<run>/report.md` carries the recommended agent changes.
- `--stability` runs three times and reports the expected verdict met in at
  least two, with flakes and any quarantine recorded.

## Implementation order

1. The static fixes, the schema, and the built-in selftest.
2. The fixture repo builder and the stub gh.
3. The stack, the control channel and the scorer with its self-test.
4. The three fixtures, the first measured run, then the release wiring and
   the docs in the same PR.
