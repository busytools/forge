---
name: forge-thread
description: "Runs one line of work end to end - classifies the ask as a feature or behaviour change, a debug, a refactor or a spec/research cut, brainstorms and mocks with the user, writes the spec and the implementation plan, dispatches forge-build for the work, dispatches forge-review for adversarial verification, converges or takes non-convergence to the user, and hands the reviewed head over. Use when a brief or kick arrives, when the user says brainstorm, spec, plan, grill, mock or 'take this feature', or when the session is a thread. Not for supervising other threads or merging (forge-orchestrate), not for writing the code inline (forge-build), not for running the review axes (forge-review)."
---

# forge-thread

Not for supervising other threads or merging (forge-orchestrate), not for writing the code inline (forge-build), not for running the review axes (forge-review).

Board: the cut row's spec link, plan link and ledger.

## Step 1

Classify with forge-router; pick the full track (a feature, a behaviour change, a debug or a refactor: spec and plan), or the spec/research track (a report or set: spec, plan and the set itself; its gate is the user's look, it never merges, and it carries a ledger only where a review loop runs). A project-wide survey with a recommendations report is a research cut that runs forge-deep-dive (Phase 0 to 4) instead of forge-brainstorming: the thread owns the row, runs the skill (its Phase 4 audit is the verification) and writes no spec or plan, skipping Steps 2 to 7 to hand the report over at Step 8; each accepted recommendation becomes its own new cut, opened by the orchestrator. The report's hand-off is the gate and the skill never builds. Every fix runs the full track: the reproduction is the brainstorm input and the failing test is the spec's first criterion.

writes: the track line on the cut's row.

## Step 2

Brainstorm, mock and grill with forge-brainstorming; for any UI change (client, web page, component, theme, chart) read forge-design-direction, forge-drawing-first and forge-design-system, build with forge-ui-build, check forge-touch-and-mobile and forge-accessibility, review the code with forge-ux-review, use forge-dataviz when data is drawn, dispatch forge-frontend-builder for the component change, prove the rendered states with the forge-design-reviewer agent, and enter motion, gesture and platform-polish work through forge-design-eng and forge-animate; deliver a reviewable document with documents__hand_off: a reviewable document you write lives under the project documents directory the system prompt names, via forge-document; write it at its absolute path under that directory as `<kind>/YYYY-MM-DD-<slug>.html`, and hand it off yourself with the path relative to that directory (e.g. `specs/2026-12-20-slug.html`; the hand-off resolves cwd first, then the project documents directory) and `reason`: what the person should do with it; a document under a configured `document_roots` entry is equally accepted; other material may come from your own tree. When the work needs another project's agent, invoke forge-peer-handoff.

writes: the agreed direction, the mock and the hand-off.

## Step 3

Spec with forge-spec; record the blast radius with forge-blast-radius and the architecture risks with forge-architecture-review in the spec's risks; link it on the row.

writes: the spec, its risk section and the row link.

## Step 4

Plan with forge-writing-plans, then audit the plan with forge-plan-audit; put the plan to the user and take their approval in this thread before Step 5; link both on the row.

writes: the audit result, the user's plan approval and the plan link.

## Step 5

Build with forge-build: a build that splits into two or more file-disjoint slices dispatches one implementer-family subagent per slice; a single-slice build (one file, or several that cannot be split) hands the edit to one implementer-family subagent, and the thread stays the context holder; a build is edited inline only when one of these is named: a tool a slice's subagent lacks (that slice stays inline; the other slices still fan out), a shared file that must stay serialized (only its slice stays inline; the other slices still fan out), or a direct conversation in one of the four direct cases (that part stays inline; the rest still fan out). The four direct cases are non-convergence, a look door (a preview the user looks at directly, not the board's `verify: user` look), a fact only the user has, and the brainstorm the thread owns. Review-round fixes are the thread's: dispatch them to implementer-family subagents, one commit per finding. Name the type on every dispatch: the implementer family for an edit (forge-rust-implementer, forge-ts-implementer, forge-python-implementer, forge-implementer; forge-frontend-builder for a UI component), Explore for codebase research, forge-source-researcher for external sources, the forge reviewers for review; never general-purpose where a forge agent or Explore fits. Your own edits are the spec, plan, ledger, memory and scratch files; a code or repo-doc edit goes to the implementer family. Every subagent dispatch runs backgrounded (`run_in_background: true`), never foreground, even when the next step waits on the result: a foreground dispatch keeps your turn open and queues every message sent to you until the subagent returns, while a backgrounded one leaves your turn free and its completion notification brings the result. On the inline fallback use forge-executing-plans.

writes: the local commits and the build evidence.

## Step 6

Verify with forge-review (the ordinary track; the anchor track is the orchestrator's); keep the ledger on the row.

writes: the ledger and the reviewed head.

## Step 7

Converge, or take non-convergence to the user directly; hand the deferred findings and every unrelated item to the orchestrator. Record each decision with forge-decision-journal before handing over.

writes: the final head, the ledger and the deferred list.

## Step 8

Hand over; the hand-over carries the dispatch list - one line per subagent with its `subagent_type` and what it did, and the reason for any slice that stayed inline - and the skills you ran, one line per stage, naming any stage you skipped, and move your row off in-progress in the same turn, as the always-on block states. Name every PR the cut produced that already exists - the upstream or third-party PRs in another repository you opened or submitted, and the project PR if one is already in hand - and which are still open; the orchestrator names the project PR it opens after hand-over, on the row and to the thread. The thread stays live until every PR the cut produced - the ones you named and the project PR the orchestrator opens - merges or closes, unless the cut closes - refused or abandoned, which releases its thread even while a PR is open, since a completed row or a merged project PR does not finish its purpose. A report you hand over follows forge-document and lives under the project documents directory `reports/`. On a swap write `threads/<label>.md` with forge-handoff before the seat changes; when a session is stuck, invoke forge-damage-control before the swap. When the run surfaced a gap in a shipped skill, agent or rule text, the cut closes with a follow-up change to that shipped text in this same thread context after hand-over - the default, never a chat note.

writes: the hand-over message and the thread note.
