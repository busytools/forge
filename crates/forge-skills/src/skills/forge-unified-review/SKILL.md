---
name: forge-unified-review
description: "Runs a multi-domain review in one pass - code, architecture, tests and security - for a project whose shape does not fit the forge families. Use when the user asks for a full or unified review of a foreign codebase. Not for a forge cut (forge-review composes the axes), not for one axis (the individual review skills)."
---

# forge-unified-review

Not for forge-review, the individual review skills.

Board: the composition's report on the row.

## Step 1

Read the change's languages, manifests and diff, and pick the axes from what is present: a Rust, Go or TypeScript change gets its family lens; an exported interface gets the API axis; a build file gets the makefile axis; tests get the test axis; a numeric change gets the math axis; a boundary move gets the architecture axis; every change gets the code lens.

writes: the axis list.

## Step 2

Run each axis in a fresh subagent, all in one parallel dispatch. Name the type on every dispatch, as the always-on forge rules state: the implementer family for an edit (forge-rust-implementer, forge-ts-implementer, forge-python-implementer, forge-implementer; forge-frontend-builder for a visible UI change), Explore or forge-source-researcher for read-only research, the forge reviewers for review; never general-purpose where a forge agent or Explore fits. Every subagent dispatch runs backgrounded (`run_in_background: true`), never foreground, even when the next step waits on the result: a foreground dispatch keeps your turn open and queues every message sent to you until the subagent returns, while a backgrounded one leaves your turn free and its completion notification brings the result. Hold each report as its notification arrives and read none until every subagent has returned, so one lens does not color the next.

writes: the axis reports.

## Step 3

Merge to one ranked list with duplicates removed, keep the cross-domain findings no single axis would raise, and order by impact and effort.

writes: the unified report.
