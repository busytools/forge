---
name: forge-skills-eval
description: "Scores one skill against a quality rubric - description and triggers, body shape and token cost, neighbour lines, board hook and the shipped-surface rules - and returns the weak axes. Use inside the monthly portfolio review or when a skill underperforms. Not for testing triggers (forge-subagent-testing), not for editing the skill (forge-skill-authoring)."
---

# forge-skills-eval

Not for testing triggers (forge-subagent-testing), not for editing the skill (forge-skill-authoring).

Board: the score in the portfolio ledger.

## Step 1

Read the asset and its description as the listing shows it.

writes: the rubric row.

## Step 2

Score the axes and name the weakest.

writes: the scores.

## Step 3

Return the fix direction per weak axis.

writes: the eval report.
