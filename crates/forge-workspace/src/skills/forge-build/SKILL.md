---
name: forge-build
description: "Use this skill for any change that writes or edits code - implement, build, fix, debug, refactor or write tests - before touching the tree: it isolates a worktree, writes the failing test first, dispatches file-disjoint work subagents, reproduces and root-causes a bug before fixing, runs the project's targeted checks, commits GPG-signed locally, and hands over the local head with evidence; a thread dispatches a build slice with it, and a bug needing a root cause runs through it. Not for planning or specifying (forge-thread), not for the review gate (forge-review), not for merging (forge-orchestrate)."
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

Build with forge-test-driven-development for a feature; with forge-systematic-debugging and forge-error-patterns for a debug; with characterization tests for a refactor, checked against forge-testing-quality-standards. In the UI track build with forge-ui-build, take tokens from forge-design-system, check forge-touch-and-mobile and forge-accessibility, and read forge-design-direction and forge-drawing-first before the markup. Where a step needs the person, invoke forge-wizard.

writes: the failing-then-passing tests and the root cause.

## Step 4

Parallelize with forge-subagent-driven-development and forge-dispatching-parallel-agents on file-disjoint slices; serialize shared files and migrations.

writes: the subagent reports.

## Step 5

Check with forge-verification-before-completion: the project's targeted tests, formatter and linter; never the full local gate where CI exists. When the session is wedged or a merge will not proceed, invoke forge-damage-control.

writes: the check evidence.

## Step 6

Commit locally, GPG-signed.

writes: the commits.

## Step 7

Hand over the local head, branch and repo with evidence. On a swap write the note with forge-handoff.

writes: the hand-over message.
