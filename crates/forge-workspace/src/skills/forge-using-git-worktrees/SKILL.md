---
name: forge-using-git-worktrees
description: "Isolates work in forge's worktree and branch rule - a task-specific branch, a clean base, a short target path, and a clean hand-over that leaves the tree fit to despawn. Use when a build starts, when the user says worktree or isolate, or before executing a plan. Not for spawning or despawning the session (forge-thread-lifecycle), not for the commit policy (forge-build)."
---

# forge-using-git-worktrees

Not for spawning or despawning the session (forge-thread-lifecycle), not for the commit policy (forge-build).

Board: the branch and worktree on the row.

## Step 1

Create the branch from the project's integration point, named for the row. First confirm the session is not already isolated - never create a worktree inside a worktree, and a submodule is not a worktree.

writes: the branch.

## Step 2

Confirm a clean base and a short target path: the baseline check passes before the first change, the worktree directory is ignored by git, and the path is short enough for the toolchain. A red baseline is reported and settled before work starts.

writes: the tree check.

## Step 3

On finish, leave the tree clean and name the commits the branch keeps.

writes: the clean exit.
