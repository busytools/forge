# Agent eval ledger

The durable record of Level-2 agent eval runs. The runner writes the run's
report under `scorecards/loop/<run>/report.md` (gitignored) and never touches
this file; the lead appends one entry per run through a normal PR: the tree
head, the fixture set, each case's verdict, the recommended agent changes,
the flake count, the model and the account, and the wall clock.

A run's recommended agent changes are proposals. Each one becomes an issue or
a board row, is implemented through the normal pull-request and review loop,
and lands in a later release than the run that produced it.

## Entries

<!-- One entry per run, newest last. -->