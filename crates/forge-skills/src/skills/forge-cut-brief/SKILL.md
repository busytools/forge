---
name: forge-cut-brief
description: "Writes the intake brief and mints the cut row: the ask in one paragraph, acceptance criteria, scope boundary, non-goals and the project's constraints. Use when the orchestrator takes a new ask, when the user says 'take this', 'open a thread' or 'here's a feature', or when a brief needs re-scoping. Not for the spec or the implementation plan (forge-spec, forge-thread)."
---

# forge-cut-brief

Not for the spec or the implementation plan (forge-spec, forge-thread).

Board: creates the row.

## Step 1

Read the ask.

writes: the ask's one-paragraph summary.

## Step 2

Write the brief under the project documents directory `briefs/` via forge-document: TLDR, ASK (the user's words, dated), What the user gets, Acceptance criteria (outcome level), Scope boundary, Non-goals, Constraints, Thread owns (what the thread decides and delivers - the design, the plan, the code and the review); measure the ask's factual claims at the branch you hand over and correct a stale or false premise in the brief.

writes: the brief file.

## Step 3

Create the cut row with tasks__create; verify: user for a feature or a spec/research cut.

writes: the row id.

## Step 4

Link the ask on the row.

writes: the row's links.
