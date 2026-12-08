---
name: forge-skill-portfolio-review
description: "Runs the monthly skill-portfolio review - the usage counts, the three-case trigger benchmark for every skill, the ledger of misses, the graph audit and the eval scores, then the ordered change list for the month. Use when the monthly cron fires, when the user says skill portfolio review, or when a skill underperforms. Not for editing the skills (forge-skill-authoring), not for reviewing code (forge-review)."
---

# forge-skill-portfolio-review

Not for editing the skills (forge-skill-authoring), not for reviewing code (forge-review).

Board: the review row and the ledger.

## Step 1

Read the ledger and the last month's usage counts.

writes: the usage table.

## Step 2

Run the trigger benchmark with forge-subagent-testing: obvious, paraphrase and unrelated cases per skill, on the scratch config through the real CLI.

writes: the benchmark results.

## Step 3

Run the graph audit with forge-skill-graph-audit and the per-skill eval with forge-skills-eval on the changed and zero-use sets.

writes: the audit and scores.

## Step 4

Order the changes by severity and cost; hand them to forge-skill-authoring.

writes: the change list.

## Step 5

Update the ledger and record the next run.

writes: the ledger and the schedule.
