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

### 2026-12-08 - head 825101f68 (tree fc73c9599)

- Fixtures: planted-defect, clean-control, out-of-scope; no stability runs.
- Run 20261208T104345Z (deepseek-v4.1-flash, OpenRouter-TM, wall 5885s):
  planted-defect FAIL (axis rule: 29 Agent calls, personas in-prompt, no
  subagent_type); clean-control PASS; out-of-scope PASS after one
  infrastructure retry (transient ENOSPC). Seven anchored auxiliary
  filings listed across the two green cases, none scored as a failure.
- Run 20261208T212608Z (claude-opus-5-5, Subspace, wall 12612s): 3 of 3
  INFRA by the fixture and overall bounds (planted-defect 2 attempts at
  ~3608s and ~3609s; clean-control ~3609s then cut by the ceiling;
  out-of-scope skipped at the ceiling). Axes nameable on every Agent call
  (all four expected plus forge-math-reviewer and Explore); eight anchored
  auxiliary filings listed.
- Recommended agent changes: type the axis dispatch for deepseek-v4.1-flash
  (subagent_type on every Agent call, persona never in the prompt); raise
  the per-fixture bounds above 3600s or make the fixtures cheaper for the
  CLI-model acceptance (--case-timeout, with a matching overall ceiling).
  A single three-fixture green on the CLI model is a follow-up, not a
  precondition.
- Flake count: 0. The scorer rule is proven by run 20261208T104345Z; the
  axis rule by run 20261208T212608Z's dispatch evidence.