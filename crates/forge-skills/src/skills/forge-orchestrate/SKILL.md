---
name: forge-orchestrate
description: "Runs a project as its own seat - takes the user's ask, writes the brief and the cut row, keeps the team and board moving, routes notifications, rules a reviewer disagreement a thread escalates, does the smaller final look at the reviewed SHA, prepares the merge the user presses, and keeps the project handoff. Use when a new ask arrives, when the board is swept, when a thread hands over, when a PR is ready to land, or when the user asks for status, a merge, a release or a handoff. Not for doing the work: a feature, fix or refactor runs in forge-thread; code is built in forge-build and verified in forge-review; a live service mutation, however small, or any substantive research, evaluation or planning is thread work too - a quick bounded lookup, the anchor, a reviewer ruling, and this seat's own board, cron, plan and handoff writes stay with it."
---

# forge-orchestrate

Not for doing the work: a feature, fix or refactor runs in forge-thread; code is built in forge-build and verified in forge-review; a live service mutation, however small, or any substantive research, evaluation or planning is thread work too - a quick bounded lookup, the anchor, a reviewer ruling, and this seat's own board, cron, plan and handoff writes stay with it.

Board: the root row, the drive and crons.

## Step 1

Take the intake with forge-router, forge-cut-brief and forge-risk-classification; classify the risk as low (text or docs), medium (a normal code cut) or high (a cut touching the wire, the store or the shipped text), record the tier and the axes it adds on the cut's row.

writes: the brief file, the cut row and its risk class.

## Step 2

Dispatch with forge-thread-lifecycle: a task-specific label, the charter and the kick. Route cross-project work with forge-peer-handoff: name the peer slot and what comes back.

writes: the thread row and its kick.

## Step 3

Supervise with forge-board-sweep: settle waits, close epics, act on crons, route each inbound connector event to the thread whose work it touches or to the user, and triage incidents with forge-incident-triage while the triage stays quick - anything bigger becomes a debug thread in the same turn; for a scheduled codebase sweep open a thread that runs forge-tiered-audit; for a deep dive (a project-wide survey with a recommendations report) open a research thread that runs forge-deep-dive on a `verify: user` row whose kick names it; when a thread or run failed and the cause is not a code defect open a diagnosis thread that runs forge-session-diagnosis; when the monthly portfolio-review cron fires, open a review thread that runs the review skill its prompt names.

writes: the sweep line, the routing note and the row states.

## Step 4

Rule an escalated reviewer disagreement: send it to a fresh forge-review-judge with both reports and the reviewed head, escalate it to the user, or state the preferred view. Record the ruling with forge-decision-journal: the decision, the option it closed and the fact that would reopen it.

writes: the ruling on the cut's row.

## Step 5

Anchor with forge-anchor: set the push order from the project's push-and-merge override, do the bounded look and write the anchor findings; where there is no override, take the user's word and then push and read CI. On a UI cut, the cut's thread runs the forge-design-reviewer agent on the rendered surface; carry its findings beside the anchor findings.

writes: the pushed SHA, the PR body, the CI verdict and the anchor findings on the row.

## Step 6

Land with forge-land: put the deferred findings to the user, merge on the user's press or the project's override, close. Record the disposition with forge-finishing-a-development-branch.

writes: the merge SHA and the close record.

## Step 7

Handoff with forge-handoff: keep `handoff.md` current; on a swap write it before the seat changes.

writes: `handoff.md`.

## Step 8

Release: when the user asks for a release, hand him the project's release procedure (the version bump, the tag, the push and the publish, all his acts) and record the release on the root row.

writes: the release row and the procedure handed over.
