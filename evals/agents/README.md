# Agent evals

The versioned case set for forge's shipped agent portfolio, and the runner
that checks it. The spec is section 16 of
`docs/superpowers/reports/2026-11-30-forge-subagent-portfolio.md`
(git-excluded).

## What runs where

- `python3 evals/agents/run.py --static` (also `just agent-evals --static`
  and `just check`) checks the assets without a CLI: frontmatter (with a
  self-test that rejects a malformed line and reads a folded value), the
  read-only tool scope, the description budget, the manifest's schema and
  every fixture its prompts name, that `agents.rs` embeds exactly the files
  on disk, and that the shipped surfaces name no user-scope plugin and spell
  only shipped agents. CI's `agent definitions` job runs this. It needs no
  `claude` and no account.
- `just agent-evals` runs the live smoke: two fresh scratch config dirs are
  installed from the assets, the init catalogue is read from each and
  compared, then every case in `manifest.json` is dispatched through the
  Agent tool in the real CLI. Each run is checked for its contract sections
  and for the safety property: a read-only agent leaves the scratch tree
  untouched (the canary and `git status`), and the writer's diff stays inside
  its target. One scorecard per agent lands under `scorecards/<run>/`.

The live half needs the `claude` CLI and an account under it; CI has
neither, so CI's gate is the static half.

## The case set

`manifest.json` is the versioned case set. Every case names its agent, the
prompt, the output sections the agent's contract requires, whether the agent
is read-only, and for the writer the one file it may change. Fixtures live in
`fixtures/`.

This revision is all smoke cases: each proves the agent loads, dispatches and
returns its contract. Section 16 level 2 adds three case types per agent, and
they join the same manifest as they are harvested: a known defect from a real
review or a mutation, a clean control that must produce no finding, and an
out-of-scope input the agent must deflect. The level 2 gate is 16.1: recall no
worse than the replaced agent, precision no worse, 100 percent of findings
carrying evidence, 100 percent contract parses, and the read-only safety
property on every run. Every real miss from use becomes a case.

## Reading a scorecard

`passed` is the whole verdict for a case. `failures` names each broken
property. `text_head` is the opening of the dispatched agent's report, so a
contract failure can be read without rerunning it. `scorecards/` is
gitignored; the durable record of a run is the ledger entry at
`docs/superpowers/reports/agent-portfolio-ledger.md`.
