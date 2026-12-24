---
name: forge-build
description: "Use this skill for any change that writes or edits code - implement, build, fix, debug, refactor or write tests - before touching the tree: it isolates a worktree, writes the failing test first where a test earns its place, dispatches file-disjoint work subagents, reproduces and root-causes a bug before fixing, runs the project's targeted checks, commits GPG-signed locally, and hands over the local head with evidence; a thread dispatches a build slice with it, and a bug needing a root cause runs through it. Not for planning or specifying (forge-thread), not for the review gate (forge-review), not for merging (forge-orchestrate)."
---

# forge-build

Not for planning or specifying (forge-thread), not for the review gate (forge-review), not for merging (forge-orchestrate).

Board: the row's in-progress update and the evidence at hand-over.

## Step 1

Read the plan and the project's conventions.

writes: the build note on the row.

## Step 2

Isolate the worktree and branch with forge-using-git-worktrees by forge's rule.

writes: the worktree and branch.

## Step 3

Build with forge-test-driven-development for a feature (TDD where a test earns its place; the skill carries the bar); with forge-systematic-debugging and forge-error-patterns for a debug; with characterization tests for a refactor, checked against forge-test-reviewer; for an existing suite's tests, forge-test-cleanup. In the UI track build with forge-ui-build, take tokens from forge-design-system, check forge-touch-and-mobile and forge-accessibility, read forge-design-direction and forge-drawing-first before the markup, dispatch forge-frontend-builder for the component change, review the code with forge-ux-review, prove the rendered states with the forge-design-reviewer agent, use forge-dataviz when data is drawn, and enter motion work through forge-design-eng and forge-animate. For a document deliverable create or edit Office or PDF files with forge-docx, forge-pdf, forge-pptx or forge-xlsx; use forge-document-conversion to read or convert one to markdown. Where a step needs the person, invoke forge-wizard. Advisory leaves by situation: forge-bug-review for an evidence-led bug hunt, forge-code-refinement for duplication and fit, forge-hook-authoring, forge-hook-scope-guide and forge-hooks-eval for hooks, forge-plugin-review for a plugin and forge-rules-eval for a rules directory, forge-authentication-patterns, forge-git-platform, forge-quota-management, forge-sem-integration, forge-service-registry and forge-usage-logging for a service or integration, forge-stewardship for the codebase's care, forge-storage-templates for a stored document, forge-loop-optimization for a profiled hot loop, forge-loop for a scheduled or self-paced repeat, forge-init for a repository's CLAUDE.md, forge-pytest-config for a Python test suite, forge-utility for a scored choice and forge-escalation-governance for an escalation decision.

writes: the failing-then-passing tests where one earns its place, and the root cause.

## Step 4

Every subagent dispatch runs backgrounded (`run_in_background: true`), never foreground, even when the next step waits on the result: a foreground dispatch keeps your turn open and queues every message sent to you until the subagent returns, while a backgrounded one leaves your turn free and its completion notification brings the result. Parallelize with forge-subagent-driven-development and forge-dispatching-parallel-agents on file-disjoint slices: a build that splits into two or more file-disjoint slices dispatches one implementer-family subagent per slice; a single-slice build (one file, or several that cannot be split) hands the edit to one implementer-family subagent, and the thread stays the context holder; a build is edited inline only when one of these is named: a tool a slice's subagent lacks (that slice stays inline; the other slices still fan out), a shared file that must stay serialized (only its slice stays inline; the other slices still fan out), or a direct conversation in one of the four direct cases (that part stays inline; the rest still fan out), and the report names the reason. The four direct cases are non-convergence, a look door (a preview the user looks at directly, not the board's `verify: user` look), a fact only the user has, and the brainstorm the thread owns. Review-round fixes are the thread's: dispatch them to implementer-family subagents, one commit per finding. Name the type on every dispatch: the implementer family for an edit (forge-rust-implementer, forge-ts-implementer, forge-python-implementer, forge-implementer; forge-frontend-builder for a UI component), Explore for codebase research, forge-source-researcher for external sources, the forge reviewers for review; never general-purpose where a forge agent or Explore fits. Your own edits are the spec, plan, ledger, memory and scratch files; a code or repo-doc edit goes to the implementer family. Serialize shared files and migrations.

writes: the subagent reports.

## Step 5

Check with forge-verification-before-completion: the project's targeted tests, formatter and linter; never the full local gate where CI exists. When the session is wedged or a merge will not proceed, invoke forge-damage-control.

writes: the check evidence.

## Step 6

Commit locally, GPG-signed.

writes: the commits.

## Step 7

Hand over the local head, branch and repo with evidence. The hand-over carries the dispatch list - one line per subagent with its `subagent_type` and what it did, and the reason for any slice that stayed inline, and move your row off in-progress in the same turn, as the always-on block states. On a swap write the note with forge-handoff.

writes: the hand-over message.
