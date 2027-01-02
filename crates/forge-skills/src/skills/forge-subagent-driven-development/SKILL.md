---
name: forge-subagent-driven-development
description: "Builds through fresh subagents - one subagent per task, file-disjoint slices, a review of each slice's report, and a parent that holds the shared decisions. Use this skill whenever a thread dispatches a build slice, the user says build through subagents or dispatch the plan, or a plan has independent tasks; invoke it before dispatching build subagents. Not for the plan (forge-writing-plans), not for parallel reads alone (forge-dispatching-parallel-agents), not for the review gate (forge-review)."
---

# forge-subagent-driven-development

Not for the plan (forge-writing-plans), not for parallel reads alone (forge-dispatching-parallel-agents), not for the review gate (forge-review).

Board: one row per slice where the cut is large, the parent's row otherwise.

## Step 1

Split the plan into file-disjoint slices, naming each slice's files, acceptance, Consumes and Produces; scan the slices for contradictions and shared-interface mismatches and rule on each before dispatching.

writes: the slice list.

## Step 2

Dispatch one fresh implementer-family subagent per slice (forge-rust-implementer, forge-ts-implementer, forge-python-implementer, or forge-implementer for a mixed or other slice; forge-frontend-builder for a UI component) with a brief file holding its exact values, the interfaces earlier slices produced, the conventions and the check; hand artifacts over as files, not pasted context. Put the image guard in any brief whose slice may generate or preview images: never Read image files into context - check programmatically (`ffprobe`, `ffmpeg`) - and if a look is unavoidable, assemble one contact sheet (a single thumbnail-grid image) at most 240 px wide and under 60 KB and Read at most one image in the whole session; an image Read puts base64 in the transcript, which is re-sent every turn, so past 8 MB every call fails with a 413, and a slice lost that way is recovered with a fresh continuation subagent - a new dispatch to finish the slice, told what is done and what is missing - never a resume, which re-sends the overflowed context. Every subagent dispatch runs backgrounded (`run_in_background: true`), never foreground, even when the next step waits on the result: a foreground dispatch keeps your turn open and queues every message sent to you until the subagent returns, while a backgrounded one leaves your turn free and its completion notification brings the result. The subagent self-reviews its diff before reporting, carries the red and green commands with their output, and dispatches none of its own - review comes from the parent. Batch small same-shape slices into one dispatch. Name the type on every dispatch; never general-purpose where a forge agent fits.

writes: the dispatch records.

## Step 3

Read each report - done, done with concerns, needs context or blocked. Answer questions and supply missing context; a blocked slice gets more context, a stronger approach or a smaller slice, never the same retry unchanged.

writes: the report replies.

## Step 4

Review each slice's report and diff against the slice acceptance, both spec compliance and quality; the report is a claim to check against the diff, and a stated rationale never downgrades a finding. A finding goes back to that slice's subagent; the parent never fixes it. Resume the same subagent for rounds one to three and use a fresh one for rounds four and five, and end every round with a scoped re-review. At the cap, adjudicate each open finding and record the ruling; deferred minors wait for the final review.

writes: the slice verdicts.

## Step 5

Serialize shared files, migrations and shared decisions in the parent.

writes: the serialized changes.
