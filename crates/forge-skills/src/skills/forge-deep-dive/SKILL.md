---
name: forge-deep-dive
description: "Run a project-wide deep dive and return one recommendations report: survey how the project works end to end, interview the user on goals and what better means, dispatch fresh review agents for the areas the survey and answers flag, and deliver a report-only document with a selection handoff. Use when the user says deep dive this project, survey the codebase, understand how it works end to end, review the architecture of the whole project, or asks what to improve after a broad look. Not for reviewing one change (forge-review), not for an idea or feature direction (forge-brainstorming), not for one system design (forge-system-designer), not for an audit sweep that files findings (forge-tiered-audit), not for a multi-domain review of one foreign codebase (forge-unified-review)."
---

# forge-deep-dive

Not for reviewing one change (forge-review), not for an idea or feature direction (forge-brainstorming), not for one system design (forge-system-designer), not for an audit sweep that files findings (forge-tiered-audit), not for a multi-domain review of one foreign codebase (forge-unified-review).

Board: the deep-dive row, the asset map, the report link and the recorded selection.

Survey a project as an architect, interview the user on their goals, dispatch the fresh forge agents that fit, and consolidate one recommendations report. Report-only - it never repairs code, and the picks become new cuts. Runs by hand as `/forge-deep-dive` or from prose like "deep dive this project"; at the orchestrator seat, open a research thread that runs it on a cut row (forge-cut-brief mints the row), and in a session with no row keep the map and selection in the report. Every project is different: nothing here may be assumed; the map decides what exists, and the user decides what "better" means.

## Phase 0 - Inventory the forge portfolio (always first)

Name the forge assets this run will use and record the map on the row (or under the report's Current state section when there is no row). The survey, interview and dispatch phases carry their own fallbacks. A missing agent or tool is never a blocker - the map records what this run actually has.

| Phase | Assets and tools - use what is available |
|---|---|
| Survey | Explore readers (read-only subagents, one per slice); forge-dispatching-parallel-agents |
| Interview | AskUserQuestion; forge-brainstorming rounds |
| Dispatch | forge-code-reviewer and the language reviewers forge-review names; forge-system-designer; forge-source-researcher |
| Report | forge-document and `documents__hand_off`; forge-claims-auditor and forge-comprehension-reviewer on the draft; the board row and forge-decision-journal for the selection |

Fallback: without subagent tools, run the survey inline or skip dispatch and say so; the interview gate and the report hand-off hold either way.

## Phase 1 - Survey (read-only source, runnable verification)

Scale changes the METHOD, never the COVERAGE: every phase and check runs to completion at any repo size. Small (up to a few thousand lines) gets an exhaustive read; medium gets a full structural pass plus deep reads of the core flows; large systems, monorepos and multi-service setups get a scope question BEFORE the deep survey (which components matter to the user?) and then entry-point tracing with targeted deep reads per component - but the degradation hunt, the doc-vs-code verification and the working model still cover everything, per component.

Read it the way a staff engineer doing due diligence would:

- layout, entry points and the real call paths
- layers, seams and dependency posture
- build, test and deploy machinery
- git history shape, ADRs and docs

Identify the stack and its idioms first, and judge patterns against the stack's norms - an idiom is not a smell. **Where docs and code disagree, the code wins** - verify every doc claim against source and record the contradiction.

You may run the project's own verification commands (build, tests, linters) as evidence; never modify source. If a previous deep-dive report exists under the project documents directory's `reports/`, read it and diff what changed since.

Output: a written working model - what the project is, how it works, what architecture is actually implemented versus envisioned. Keep it; every later phase consumes it, and it becomes the report's detailed current-state section.

**Fan out read-only Explore readers per slice.** Background one Explore subagent per slice (entry points, core flows, build and deploy, data, docs and history; or one per component in a large repo), each asked for `file:line` anchors on every claim, and merge the answers into the working model. Dispatch with forge-dispatching-parallel-agents. Never edit during the survey.

**Hunt the degradation classes explicitly.** Each has a practical discriminator:

- **Speculative generality** - abstractions, factories, plugin registries, config surface with no second implementation or no real consumer. Test: name the second implementation or the first caller; if you cannot, it is a candidate.
- **Dead-but-attached (lava flow)** - wired, compiling, tested-looking code that no real caller reaches: routes with no client, branches whose enabling condition nothing can set, flags pinned off. Test: walk from real entry points outward; anything wired but never reached is a candidate. **Liveness is a user question, not a code question** - collect these as interview items, never conclude "dead" alone.
- **Identity chains** - wrapper, pipeline or adapter layers where each hop adds nothing; N names for one operation. Simplifiable with zero behavior change.
- **AI-generation residue** - resilience patterns (retry, circuit breakers) on in-process calls, defensive code for impossible states, reinvented platform primitives, option/config surface nothing sets, tests that validate the implementation's own assumptions.

These are survey-level hunts; exhaustive per-smell detection belongs to the Phase 3 dispatches, not this phase.

## Phase 2 - Interview (gate - no final recommendations before it)

Interview the user about: architecture goals for this project, hard constraints, current pain points, and what "better" means here. Questions must grow out of survey findings - never a generic checklist. Include one liveness question for every dead-but-attached candidate: "does anything real use this path - and if it died, was that by plan (remove) or is it still planned (keep, and say so in the docs)?" Only the user knows that; the survey only knows it looks dead.

Deliver the questions with AskUserQuestion and work forge-brainstorming rounds (one question at a time, the question that unblocks the most others first); without them, run your own rounds. Iterate until a further question would only repeat an answered one. The user's answers are the evaluation criteria every recommendation is later measured against.

## Phase 3 - Dispatch

From the Phase 0 map, pick the forge agents that genuinely fit this project and the user's stated goals. Brief each dispatch with three things: (a) the working model, (b) the user's goals, (c) the specific question this dispatch must answer.

Run every dispatch read-only and backgrounded (`run_in_background: true`), briefed before it starts - never run one cold. Every diff reviewer takes a diff or commit range: for a survey-flagged hotspot (or an area the answers flag), hand it the change window that defines the hotspot (the file's recent commit range or the range since the previous report) with the survey's `file:line` anchors.

| Agent | Pick it for |
|---|---|
| forge-code-reviewer and the language reviewers forge-review names | a survey-flagged hotspot, scoped to its change window |
| forge-system-designer | a boundary question |
| forge-source-researcher | an external comparison |

If none genuinely fit, skip dispatch; the survey and interview already carry the report.

## Phase 4 - Report, then selection

Write one report through forge-document at `reports/YYYY-MM-DD-<slug>.html` under the project documents directory, led by the template's TLDR block, with these four sections in place of the default Report skeleton, in order:

1. **Current state in detail** - the full working model, at whatever depth the survey reached: components, real call paths, seams, dependency and build posture, and every envisioned-versus-implemented gap. This section is a deliverable the user reads, not internal scratch.
2. **Dispatch findings** - each dispatched agent's findings, attributed.
3. **Recommendations** - prioritized, each mapped to the user's stated goal, and each carrying feasibility (effort, risk, dependencies) plus one or two viable approaches with their tradeoffs, so the user can choose an approach and judge whether the recommendation goes through at all.
4. **Selection handoff** - the recommendation list formatted for picking.

Before handing it off, dispatch forge-claims-auditor on the report's factual claims and forge-comprehension-reviewer on its prose, then fold their corrections into the draft.

The report's bar: **exhaustive, clear, factual, to the point, concise.** Exhaustive in coverage - every finding present; concise in expression - no padding, no hedging, no restating the code back.

Hand it off with `documents__hand_off` (`reviewable: true`) and `reason`: what the person should do with it; summarize in chat, then walk the user through the picks with AskUserQuestion and record the selection with forge-decision-journal (`decisions/YYYY-MM-DD-<slug>-decisions.html`) on the row (or in the report's Selection handoff when there is no row).

**That selection is the terminal state: the orchestrator opens each accepted recommendation as its own new cut (forge-cut-brief), never this skill. Report-only throughout - no fixes, no source edits, no workarounds.**

## Red Flags - STOP

- Writing final recommendations before the interview has happened
- Recommending off the README without verifying it against the code
- Running solo because no agent "came to mind" - the recorded map, not recall, decides
- Fixing anything - this skill reports, never repairs
- Firing on a single-change review - use forge-architecture-review or forge-review
- Writing the report as a root markdown file instead of a forge-document report under `reports/`

| Excuse | Reality |
|---|---|
| "User unreachable, noted questions at the end" | Questions-after-report is a debrief, not an interview. Stop at the gate. |
| "No agent fit, so I did it all myself" | Dispatch is chosen from the recorded map, not recall. Re-check the map. |
| "Docs say hexagonal" | Code wins. Verify every doc claim against source. |
| "Generic best practice is fine" | Recommendations the user's goals cannot evaluate are filler. Interview first. |
