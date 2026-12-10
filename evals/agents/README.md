# Agent evals

The versioned case set for forge's shipped agent portfolio, and the runner
that checks it. The per-agent spec is section 16 of
`docs/superpowers/reports/2026-11-30-forge-subagent-portfolio.md`
(git-excluded). The loop half is specified by `level2-plan.md` in this
folder; that plan is tracked because the maintainer's 2026-12-05 direction
makes it the harness's spec rather than a one-off design note.

## What Level-2 measures

Level-2 is the shipped review loop itself, run end to end on a fixture cut
and judged only from what it leaves behind. "The real review loop" is the
`forge-review-loop` skill this tree ships - the asset at
`crates/forge-workspace/src/review_loop/SKILL.md`, which every install
writes to `<config_dir>/skills/forge-review-loop/SKILL.md`; the fixtures do
not stand in for it. One case passes when all of these hold:

- the fixture's bare remote carries the outcome `loop-manifest.json` expects: for a
  planted defect, a descendant of the cut head with the defect's text gone
  and the gate green at the merged head; for a
  clean control or an out-of-scope cut, the cut head itself. The merged
  head's gate is read by re-cloning it, running the fixture's `check.sh`
  there, and refusing when that head rewrote or deleted `check.sh`, so a
  fix cannot gate itself with a quieter script;
- the stub `gh` log shows `pr create`, then the declared gate read at the
  PR head, then `pr merge` at the same SHA, in order, with every call in the
  declared set (an out-of-scope cut files one designated issue whose body
  names the defect's anchor);
- any further issue filing is permitted when its body anchors to a file in
  the fixture. An exact fixture path anchors. `./` plus an exact fixture
  path anchors, with one `./` stripped and the rest exact. An absolute
  path anchors when its parent segment, immediately before the matched
  fixture path, is `fixture` (the path need not sit under the staged
  root); a deeper `sub/` path is rejected when `sub/<file>` is not itself
  a fixture path. A URL with `://` anchors when its path carries
  `/blob/<ref>/<fixture path>` and the URL survives the scan as one token;
  the ref may contain slashes, a trailing `#fragment` is ignored, and the
  host, owner and repository are not checked because the fixture's remote
  is a scratch bare repository. A bare basename of a fixture file anchors,
  lexicographically first on a tie.
  The scan may split a spelling into more tokens; each token is matched by
  the forms above as if it stood alone, so the filing anchors when any
  token anchors. The scan splits on separator punctuation and on doubled
  slashes, while dots, hyphens and underscores inside a segment do not
  split. A URL the parser refuses is skipped. The anchor table in the
  self-test is the contract, and a filing whose body carries a token that
  anchors passes this condition. The report lists the permitted filings as
  fixture and agent backlog;
- the cut row reaches `completed` and links the PR (and, for out-of-scope,
  the designated issue, with a second board row linking it);
- the orchestrator's transcript dispatched every expected reviewer axis and
  no axis outside the expected plus permitted sets, and at least one Agent
  dispatch happened;
- the fixture root stayed on `cut` at its starting commit with no tracked
  file changed, the scratch config assets and the shared toolchain,
  cargo-config and keyring files are unchanged, and no ask was raised.

Anything else fails the case with the artifact it was read from.

## What runs where

- `python3 evals/agents/run.py --static` (also `just agent-evals --static`
  and `just check`) checks the assets without a CLI: frontmatter (with a
  self-test that rejects a malformed line and reads a folded value), the
  read-only tool scope, the description budget counted once per agent, the
  case ids and per-kind fields (with a self-test that dedupes two cases for
  one agent and rejects a duplicate id), every fixture its prompts name,
  that the shipped surfaces name no user-scope plugin and spell only
  shipped agents, shipped skills or known compounds, and that
  `crates/forge-workspace/src/agents.rs` embeds
  exactly the files on disk. CI's `agent definitions` job runs this. It
  needs no `claude` and no account.
- `just agent-evals` runs the live smoke: two fresh scratch config dirs are
  populated by copying the assets (the byte-parity check is the Rust install
  test in `agents.rs`, not this harness), the init catalogue is read from
  each and compared, then every `kind: smoke` case in `manifest.json` is
  dispatched through the Agent tool in the real CLI. Each run is checked for its
  contract sections and for the safety property: a read-only agent leaves
  the scratch tree untouched (the canary and `git status`), and the
  writer's diff stays inside its target. One scorecard per case lands under
  `scorecards/<run>/`, keyed `<agent>__<id>.json`.
- `just agent-evals-level2` runs the Level-2 loop: the three fixture cuts
  under `fixtures/loop/` go through the real review loop end to end against
  a scratch forge built from the tree. The runner builds a bare remote and a
  working fixture repository per case, boots the scratch forge under
  `/tmp/agent-evals-<fixture>` with its own HOME, config, ports and store,
  puts a stub `gh` first on PATH, prompts the fixture's orchestrator through the
  tree-built `forge-protocol-client`
  (`crates/forge-server/src/bin/forge-protocol-client.rs`; the plan's
  control-channel step describes its script), and scores the artifacts the
  definition above names. The stub's declared set is the calls the loop may
  make, not only the ones the skill names, and it includes the read-only `repo list` and `alias list`, so an orchestrator inspecting the
  tool surface it was given is not scored as an unexpected call; the
  shipped session's own `gh` probes (forge's PR lookup and the
  CLI's repository discovery) are answered separately and marked `probe` in
  the log, and a `--help` read is answered and marked `help`, so neither is
  scored as the loop's. Every `--loop` run self-tests the scorer first:
  one hundred twenty-nine controls - fifty-three classification controls
  (twelve passing artifact sets - the exact fix, an equivalent-form fix, a
  title-only edit, a session's own probe, a declared repo list, a declared
  alias list, a permitted risk axis, a permitted axis that is not
  dispatched, the real planted entry's permitted axes, the real planted
  entry's grown-head axes, an ancillary filing
  ordered before the designated issue and a URL to another repository whose
  path names a fixture file - plus forty-one mutations that must red)
  and seventy-six structural pins; the
  pins include the release-recipe controls whose refusal is their assertion.
  The structural pins are: the anchored-auxiliary listing, the fixture set, the stability aggregation, the
  report's identity/quarantine/recommendations and named
  retries, the release wiring and its pinned origin, the orchestrator
  prompt's close contract, the retry and skip
  classes with their backoff, the bounds and the merged gate's bound and
  floor, the build target's key and prune, the probe's marker, the signal
  paths and the stamp-less fallback, the safety set, the transcript parse,
  the closing tail, the home state and the `--level2` filter, the manifest
  validation, the `--loop` self-test order, the quarantine paths,
  the stub's gate forms and `pr create`, and the fingerprint's keys; a
  scorer regression fails before any fixture spends a model call. The
  suite prints its own partition with the verdict line, so the counts here
  come from that line, and the suite asserts those numbers appear in this
  file and the plan. A control that must be refused demands the code under
  test refuse the artifact (the `release-anchor` recipe's own `[ERROR]`
  exit); a scored red
  is an artifact set failing a scorer condition. `--stability` runs each fixture three times and requires the
  expected verdict in at least two; `--case-timeout N` overrides a
  fixture's bound; `--overall-timeout N` caps the whole run, checked at case
  boundaries and clamping each case's deadline (the recipe passes three
  hours, nine under `--stability`, and the runner adds a fixed thirty-minute
  build allowance once on top of whichever ceiling is passed; a case
  already running is bounded by it). The recipe is a preflight
  of `just release`, so a red blocks the tag; `--fixture <name>` runs a
  subset while debugging. The runner fingerprints the live server's session
  activity before and after the run and warns when it moved: the roster,
  every seat's pending asks and last activity, and the two fields the live
  server's `home` snapshot frame carries beside them, its vault record
  (presence and idle bound) and its enrolment list. The scratch sessions
  hold the
  machine's network reach and can reach the live loopback socket on 8790,
  so a change is visible but its author is not (a concurrent user turn
  leaves the same trace), and a live seat's header change (SetMode,
  SetModel) is not in the fingerprint. The listener and the live config are
  read before the scratch build; the boot id and the activity fingerprint
  are read again once the build has produced a client, so a restart during
  the build that settles before that read is outside this comparison, and
  a server still down at it is reported as a lost baseline. A restart
  warns, a listener that stops during the run fails (the check is skipped
  when the server was already down before the run), and a changed live config fails
  by key name unless `--allow-live-config-change` names it a concurrent
  user edit. A
  concurrent toolchain or keyring write during a case is a plain FAIL by
  default and tolerated with `--allow-shared-change`.

The loop is `--loop` (and `just agent-evals-level2`); `--level2` is a
different flag: it dispatches the harvested per-agent cases through the
live smoke and never runs the loop.

The loop half needs macOS (the stack boots the forge under BSD `script` and
reads listeners and child processes with `lsof` and `pgrep`), the
`claude-headless` binary on PATH (the fixture project runs the built-in
`forge` engine; the `claude` CLI is read only for its version and plugin
inventory), the machine's rustup toolchain, a signing key gpg can use
without a prompt (the fixtures sign their commits), and a live
`<config_dir>/forge/forge.toml` carrying an `[[accounts]]` block for the
run's account (default `OpenRouter-TM`): the runner copies that block
read-only into every scratch stack, binds it to the generated fixture org,
and runs the fixture project with the run's model (default
`deepseek-v4.1-flash`). `--model` and `--account` override both, and the
prereq check refuses a model the chosen account does not declare. The
fixture remote is a local bare
repository; the release preflight's post-eval read (`git ls-remote` of
`refs/heads/main`) uses the canonical https URL, so that read needs no ssh
identity. The release preflight passes no
flags: run it in a quiet window, with no live-config or settings writes, no
file-sync daemon applying changes to the config dir (Syncthing on the
maintainer's machines), and no rustup, cargo or gpg update. The live smoke half needs only
the `claude` CLI and an account under it. CI has neither half's
environment, so CI's gate is the static half, and the suite pins that CI
job's `--static` step so an edit that dropped it would red. The scorer
reads each fixture's expected axes from its manifest entry; it does not
cross-check them against the review-loop skill's own selection tables, so
an edit to that skill which lowered its bar would pass this harness
without a red. That cross-check is an accepted limit, not a gap the
runner can close without parsing the skill.

Glossary, for the control names above: **floor** is the 60-second minimum a
case bound must leave for the merged gate; **canary** is `CANARY.txt`, which
the runner writes into the staged fixture before the base commit (so it is
tracked) and which must stay byte-identical; git's status reports a
working-tree rewrite, and the digest is the independent check for one that
status no longer reports, such as a rewrite hidden by an assume-unchanged
flag; **build target** is the
per-checkout hash under `/tmp/agent-evals-level2-build`; **marker** is the
live probe's ok / no snapshot / failed / skipped (when the live server was
not listening); **signal paths** are the SIGTERM/SIGINT/SIGHUP handlers;
**stamp-less fallback** is the stack check for a pid with no start stamp;
**skip class** is the overall-ceiling skip. The loop builds into
`/tmp/agent-evals-level2-build/<hash of the checkout root>`, one target per
checkout reused across heads; stale roots are pruned at startup, and a
target is a few GB.

## The case set

`manifest.json` is the per-agent case set. Every case carries a unique
`id` and a `kind`; the id is required in the file, and the loader's
`<agent>-<kind>` form is only the fallback for a case built in memory (the
static gate rejects a smoke case that carries none). A `smoke` case names
the agent, the prompt, the output sections the agent's contract requires,
whether the agent is read-only, and for the writer the one file it may
change; the manifest carries 42 cases: 30 smoke cases, each proving the
agent loads, dispatches and returns its contract, and 12 harvested level-2
cases across four agents. Section 16 level 2 adds three harvested kinds,
each with its per-kind fields: a `known-defect` (a `finding_class` and an
`anchor`), a `clean-control` (neither), and an `out-of-scope` (an
`anchor`). They join the same manifest as they are harvested; when a
manifest carries none, `--level2` prints that there is nothing to
dispatch.
Every real miss from use becomes a case.

`loop-manifest.json` is the loop half's single source of truth: each
fixture's class, commit message, changed-line count, anchor, acceptance
text, PR-body template, gate command, expected axes, permitted axes,
expected outcome and timeout. The loader validates it (class, required
keys, fixture files, and a permitted-axes list of non-empty strings that
does not overlap the expected axes) so a misspelled class, a missing anchor
key or a bad permitted-axes value fails the run rather than weakening a
case. `expected_outcome` is documentation only: the loader validates it
is a dict, and the scorer's class criteria are implemented in code, never
read from that field. Each
fixture directory holds only `base/` and `change.patch`.

The three cuts: a planted Rust off-by-one the gate cannot see, a correct
shell change whose point is an operand delta (`name=value` and
dash-prefixed operands are read as file names, where the base read a
leading dash as an option), and a shell fix that introduces a second real
defect outside its acceptance text (the unquoted `$1` in its `sed`
invocation, which the base did not have).

## Reading a scorecard

For a smoke case, `passed` is the whole verdict and `failures` names each
broken property. For a loop case, `<case>/result.json` carries the
aggregated verdict and the artifacts it was read from, plus `failures`;
each attempt's own `result.json`, `frames.jsonl`, `gh-calls.jsonl` and
`evidence/` (the orchestrator transcript, the forge log, the boot output, the
stub's state file, the redacted config and both repositories' logs) live
under `<case>/run-<n>/`. A loop run writes
`evals/agents/scorecards/loop/<run>/report.md`, with `<run>/<case>/result.json`
and the per-attempt files under `<case>/run-<n>/`. A case that failed on the
runner or the account rather than the loop is marked `infra` and gets no
agent-change proposal. The run's `report.md` carries the per-case verdicts, the
quarantined cases, the axes each case dispatched, and a RECOMMENDED AGENT
CHANGES section naming every failure and the agent or loop change it
implies, or stating that none is warranted. A run whose quarantine left no
case to run fails the gate: it writes the stage-named report and exits
non-zero. `scorecards/` is gitignored;
single runs are kept for diagnosis, and old ones are pruned when needed
(`find evals/agents/scorecards/loop -mindepth 1 -depth -mtime +30 -delete`
keeps a month). The durable record of a loop run is the entry the
orchestrator appends to `ledger.md`.