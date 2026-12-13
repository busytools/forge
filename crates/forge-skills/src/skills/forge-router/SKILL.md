---
name: forge-router
description: "Classifies a new ask or a session's first turn and names the workflow to load - forge-orchestrate for project-level work, forge-thread for one line of work, forge-build for a dispatched build slice, forge-review for a verification round - then names the specific skills that workflow will invoke. Use at the start of any session, when a new ask arrives, or when a thread classifies its work. Not for doing the work itself; the named workflow runs it."
---

# forge-router

Not for doing the work itself; the named workflow runs it.

Board: none.

## Step 1

Classify the ask as a feature or behaviour change, a debug, a refactor or a spec/research cut from its words and the session's state.

writes: the classification line in the reply.

## Step 2

Name the workflow and the first leaf it runs: forge-orchestrate -> forge-cut-brief; forge-thread -> forge-brainstorming on the full track (every fix included) and on the spec/research track; forge-build -> forge-using-git-worktrees; forge-review -> forge-requesting-code-review.

writes: the workflow name and the leaf.

## Step 3

Stop; do not run the work yourself.

writes: nothing.
