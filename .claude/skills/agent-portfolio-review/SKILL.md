---
name: agent-portfolio-review
description: Use when the monthly agent-and-skill portfolio review falls due, when a shipped review agent or skill underperforms, sits idle, never triggers or duplicates a shipped agent, or when a candidate agent or skill design needs evaluating against transcript evidence before it joins the shipped set.
---

# Agent and skill portfolio review

Keep the shipped agent and skill portfolios improving on evidence, once a month: autonomously for small changes, with the maintainer's call for structural ones. Agents and skills are measured from the same transcript window and recorded in one ledger.

## The cadence and its cron

- The orchestrator owns the monthly cron created with `cron__create`; its prompt names this skill, the ledger and both asset roots. On each run check the schedule (`cron__list` where visible, else ask the orchestrator), recreate or flag it if missing or stale, and if the ledger's last entry is more than one cycle old record the missed run and continue.
- The ledger is `reports/agent-portfolio-ledger.md` under the project documents directory (the derived per-project directory beside the transcripts and memory, defined in `docs/book/src/configuration.md` under `document_roots`). The prior reports stay at the frozen legacy `docs/superpowers/reports/` path: `2026-11-30-forge-subagent-portfolio.md`, `skills-portfolio-2026-12-05.md`, `emil-skills-research-2026-12-18.md`, `skills-coverage/` and the earlier monthly review reports; read those prior reports from the main checkout, never a thread worktree.
- When the ledger has no entry after the shipped skills landed, use the shipped install/release date as the window start and record the gap in the entry.

## Inputs, re-read every run

Nothing comes from memory. Read:

- the ledger and every revision of both portfolio reports;
- the maintainer's review comments on those reports and the PRs that touched agents or skills;
- the transcript scan over `~/.claude/projects/*/*.jsonl`, ALL projects and ALL sessions including thread and worktree sessions and subagent sidechains. Parse `Skill` tool calls (`input.skill`) and `Agent` dispatches (`input.subagent_type`). Do not exclude thread kicks, peer messages, crons or task notifications from usage: classify each root call's trigger source (hook, kick/charter, handoff prompt, handoff banner, peer message, task notification, task board prompt, human prose, compaction) and whether the call is a root or chained from another skill. A human turn is a user record with a UUID `uuid` (not a `forge_...` id) whose text is not an injected template; forge prompts, kicks, envelopes and notifications are not Ved's words. A subagent sidechain's dispatch prompt is a UUID record too: classify sidechain roots as subagent dispatch, not human prose, and count root trigger sources on parent session files. Counts are a floor: transcripts prune (about 30 days) and a session that wrote no transcript cannot appear. Cron and timer prompts (`forge_prompt_*` entries other than a peer envelope) are not human prose.
- the current assets: shipped skills under `crates/forge-skills/src/skills/` plus `crates/forge-skills/src/handoff/`, `wizard/` and `review_loop/`; shipped agents under `crates/forge-skills/src/agents/`; the pin and installer tests (`crates/forge-skills/tests/skill_pins.rs`, `crates/forge-workspace/src/agents.rs`, `crates/forge-workspace/src/handoff.rs`);
- the discovery channels and sources the portfolio report lists, plus a fresh search around every gap this run names; read primary sources (URL, retrieval date, quote), never a search-result summary alone;
- installed user-scope skills, installed plugins, and what changed since the last run.

## Process

1. Re-run the scan and build both metric sets from one window. Agents: dispatches per type and the implementer-family share per family, error rate, rounds to converge, accepted findings, idle days, general-purpose absorption by category (build slice, review, docs, research), thread inline code-edit share and zero-delegation edit sessions in the current-rule window, stage-skill loads on edit threads, untyped or invalid `subagent_type` values, and the low-use tail (Go trio, makefile, safety-critical, incident-diagnoser, release-auditor). Skills: calls, sessions, projects, root vs chained, root trigger source, chain parents and children, last used date, and the transition graph and hubs (which skills lead to which). Compare against the ledger's last run; flag regressions, idle agents, never-triggered skills and fallback signals. Before blaming a zero-use skill's description, check the model-visible skill listing: read the block headed `The following skills are available for use with the Skill tool:` from a current session transcript (or render it with `skill_listing_text`, computing the budget with `listing_budget`, in `crates/forge-skills/src/runtime/listing.rs`), count shipped skills shown with a description against those shown as a bare name, and treat a bare-name skill as a listing-budget defect rather than a trigger defect, since the model never sees its description.
2. Run scenario-miss checks, not only counts. For each workflow event or step, compare event volume with the skill it names: task-board prompts vs `forge-board-sweep`, handover messages vs `forge-anchor` and `forge-land`, handoff prompts vs `forge-handoff`, UI sessions and client commits vs the design family, document work vs document skills, failed sessions vs `forge-session-diagnosis`. Quote the session ids and the user text. Flag an inner leaf the outer workflow names but sessions rarely load as a placement or trigger defect, not as a verdict on the leaf's value.
3. Stocktake every skill and agent: Keep, Improve, Update, Retire, Merge into X, Move out of shipped, or Deprioritize (`name-only`, `user-invocable-only`, `off`). Improve changes a kept asset's text; Update refreshes its evidence or cross-references. Each verdict names its evidence (usage or scenario occurrence, asset path) and, for Retire or Merge, what covers the need. Classify zero-use by cause: maintainer-only tooling shipped by mistake, duplicate of a shipped agent, occasion not yet seen, or obsolete. Carry unchanged verdicts forward in a verdict record; usage is evidence, never a veto on its own. Keep a **parked register** in the ledger: every skill or agent removed from shipped or retired records what it did, the last commit that holds its text, its cover and the trigger that would bring it back; re-read it every run so a later need restores it rather than re-authoring it. Run the seven-point rubric (section 4.3), a negative test (a prototype whose control case must fail) on candidate agents, and the parity test (section 11.4) on any changed agent, in `2026-11-30-forge-subagent-portfolio.md`.
4. Trigger benchmark: for changed skills, zero-use skills nominated for Keep, and top hubs on rotation, write the obvious, paraphrase and unrelated cases and run each in a fresh session with and without the skill (baseline), recording fired or not and the full response. Do not benchmark every skill every month unless the prior cut changed many. Fold every miss into a description or placement fix.
5. Graph and gates: run the reachability and neighbour audit (every workflow-named skill exists, every shipped skill is reachable, no orphan) and the static pin tests. For any import: check maintenance and fit, then benchmark its triggers; per the maintainer's ruling an imported skill becomes forge's own with no upstream attribution, notice or source reference in the shipped skill text; the repo-side `crates/forge-skills/NOTICE.md` records the upstream licences and commits.
6. Rank the month's changes by evidence strength and user value against cost, across add, improve, cut or deprioritize, and import. Apply the small ones through the normal branch, review and merge flow; put structural ones to the maintainer with the evidence.
7. Improve this skill: record what the scan missed, what a verdict got wrong, and update this file in the same change. Keep the ledger's own header path current with the ledger path this skill names under "The cadence and its cron".

## Gates

- Any changed agent or skill passes the install-bytes and pin tests (`crates/forge-skills/tests/skill_pins.rs`, `crates/forge-workspace/src/agents.rs`, `crates/forge-workspace/src/handoff.rs`).
- A cut or merge names the cover, passes **coverage parity** (every step and check of the leaf lives in the target agent or hub before the leaf is cut, so capability never regresses), updates every caller and the exact ordered shipped list in the installer tests; a removed shipped skill's installed directory is swept at boot when its name is added to `retired_skills()` (`RETIRED_SKILLS` in `crates/forge-skills/src/skills.rs`).
- A new shipped skill is under 500 lines, ASCII, with no local paths and with the `Not for` and `Board:` lines; the shipped-asset rule applies.

## Autonomy

Small, evidence-backed changes go through the normal branch, review and merge flow without asking: a checklist refinement, a prompt or description fix, a new finding class inside an approved family, merging a redundant leaf into its hub with the cover named, retiring an idle agent that has a named cover.

Wait for the maintainer on structural changes: adding or removing a shipped skill or agent, changing the shipped count or grouping, moving maintainer-only assets out of shipped, importing a third-party skill, flipping a plugin key, or anything that changes a shipped, user-visible surface.

## Output

Append one ledger entry: date, window and cutoffs, inputs read, the agent and skill metrics tables, trigger-source and root/chained breakdown, hub graph summary, scenario misses with evidence, stocktake verdict table with reasons, parked-register changes, online sources read, decisions with evidence, changes made (PR numbers), deferred items, questions for the maintainer, and what to watch next month. Hand the full report to Ved as a reviewable document through `documents__hand_off` and post one monthly note to the orchestrator with what changed and what needs Ved's call.
