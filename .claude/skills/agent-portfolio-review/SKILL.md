---
name: agent-portfolio-review
description: Use when the monthly agent-portfolio review falls due, when a shipped review agent underperforms, sits idle, or is absorbed by general-purpose work, or when a candidate agent design needs evaluating against transcript evidence before it joins the 30.
---

# Agent portfolio review

Keep the shipped agent portfolio improving on evidence, once a month: autonomously for small changes, with the maintainer's call for structural ones.

## The cadence and its cron

- The orchestrator owns a monthly cron created with `cron__create` whose prompt names this skill and the ledger. On each run, check `cron__list`: recreate the cron if it is missing or stale, and if the ledger's last entry is more than one cycle old, record the missed run and continue.
- The ledger is `docs/superpowers/reports/agent-portfolio-ledger.md` (git-excluded). The spec is `docs/superpowers/reports/2026-11-30-forge-subagent-portfolio.md`. Both live in the main checkout, not a thread worktree.

## Inputs, re-read every run

Nothing comes from memory. Read:

- the ledger and every revision of the report;
- the maintainer's review comments on the portfolio report, and the PRs that touched agents;
- the transcript scan: the parent session files under `~/.claude/projects/*/*.jsonl`, parsed for tool-use lines and dispatch types. Exclude known templates (peer messages, thread kicks, crons, task notifications) and worktree sessions, as the report's method section does; counts are a floor;
- the current assets under `crates/forge-workspace/src/agents/`, the eval manifest at `evals/agents/manifest.json`, and the replacement map in the report;
- the discovery channels (the official and community marketplaces, the large collections, the GitHub topics) and the language review sources the report lists;
- what changed in the installed plugins on this machine since the last run.

## Process

1. Re-run the scan and rebuild the metrics: dispatches per type, error rate, rounds to converge, accepted findings, idle days per agent.
2. Compare against the ledger's last run. Flag a regression (error rate or rounds rose), an idle agent (no dispatches in the period), and a fallback signal (general-purpose absorbing work an agent should own).
3. Evaluate candidate designs against the seven-point rubric: one trigger, least-privilege tools, a fixed output shape, evidence per claim, pinned model or documented inherit, a named failure mode, no persona padding. Prototype a candidate with a negative test before proposing it.
4. For any changed agent, run the parity test: the old and the new definition on the same input; every finding class the old one produced has a place in the new output, and the new output adds at least one required element (failure scenario, attack path, citation, state evidence, gate evidence). Update the asset, the report and the ledger in the same change.
5. Improve this skill: record what worked, what was missed, and update this file in the same commit.

## Gates

- `just agent-evals --static` (also in `just check` and CI's `agent definitions` job) checks frontmatter, tool scopes, the description budget, the asset/table set, the no-plugin-names rule and the frontmatter self-test. The install-bytes gate is the Rust test in `crates/forge-workspace/src/agents.rs`; the catalogue and dispatch gates are live-only, through `just agent-evals`. All of them pass before an agent change lands.
- The benchmark (`just agent-evals`) runs on the changed agents before a release that changes agents and in this monthly loop; the blind sample runs quarterly. Every real miss from actual use becomes a benchmark case.

## Autonomy

Small, evidence-backed changes go through the normal branch, review and merge flow without asking: a checklist refinement, a prompt fix, a new finding class inside an approved family, retiring an idle agent that has a named cover.

Wait for the maintainer on structural changes: adding or removing a whole family, changing the 30-agent size or grouping, flipping a plugin key, or anything that changes a shipped, user-visible surface.

## Output

Append one ledger entry: date, inputs read, the metrics table, each decision with its evidence, the changes made (PR numbers), and what to watch next month. Post one monthly note saying what changed and what needs the maintainer's call.
