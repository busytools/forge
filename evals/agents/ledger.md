# Agent eval ledger

The durable record of Level-2 agent eval runs. The runner writes the run's
report under `scorecards/loop/<run>/report.md` (gitignored) and never touches
this file; the orchestrator appends one entry per run through a normal PR: the tree
head, the fixture set, each case's verdict, the recommended agent changes,
the flake count, the model and the account, and the wall clock.

A run's recommended agent changes are proposals. Each one becomes an issue or
a board row, is implemented through the normal pull-request and review loop,
and lands in a later release than the run that produced it.

## Entries

<!-- One entry per run, newest last. -->

### 2026-12-08 - run 20261208T104345Z, head 72e4b5869 (tree 00e55bb6)

- Model deepseek-v4.1-flash, account OpenRouter-TM; wall clock 5885s;
  single run, no stability passes (flake count 0).
- Fixtures: planted-defect, clean-control, out-of-scope.
- planted-defect FAIL: the orchestrator made 29 Agent calls with the
  personas written into the prompt and no subagent_type on any call, so the
  axis rule could not be scored; every other structured condition held.
  clean-control PASS; out-of-scope PASS after one infrastructure retry
  (transient ENOSPC).
- Anchored auxiliary filings: six across the two green cases (three each),
  seven across all three cases; none scored as a failure.
- The anchored-auxiliary rule is proven here: the two green cases carried
  six real ancillary findings, all anchored to fixture files and listed.

### 2026-12-08 - run 20261208T212608Z, head 825101f68 (tree fc73c9599)

- Model claude-opus-5-5, account Subspace; wall clock 12612s; single run,
  no stability passes (flake count 0).
- Fixtures: planted-defect, clean-control, out-of-scope.
- 3 of 3 INFRA by the fixture and overall bounds: planted-defect two
  attempts at 3607.8s and 3609.1s; clean-control 3609.1s then cut by the
  overall ceiling; out-of-scope skipped at the ceiling.
- Axes nameable on every Agent call (all four expected plus
  forge-math-reviewer and Explore); eight anchored auxiliary filings
  listed.
- The axis rule is proven here: every dispatch carried subagent_type.

- Recommended agent changes (both runs): type the axis dispatch for
  deepseek-v4.1-flash (subagent_type on every Agent call, persona never in
  the prompt); raise the per-fixture bounds above 3600s or make the
  fixtures cheaper for the CLI-model acceptance (--case-timeout, with a
  matching overall ceiling). A single three-fixture green on the CLI model
  is a follow-up, not a precondition.