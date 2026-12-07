---
name: forge-skills-eval
description: "Scores one skill against a quality rubric - description and triggers, body shape and token cost, neighbour lines, board hook and the shipped-surface rules - and returns the weak axes. Use inside the monthly portfolio review or when a skill underperforms. Not for testing triggers (forge-subagent-testing), not for editing the skill (forge-skill-authoring)."
---

# forge-skills-eval

Not for testing triggers (forge-subagent-testing), not for editing the skill (forge-skill-authoring).

Board: the score in the portfolio ledger.

## Step 1

Read the asset, its description as the listing shows it, and the body as a session first meets them. Check that the description carries the whole trigger surface: every trigger and every refusal sits there, and the body carries no separate when-to-use list that a selection never reads; every alternative skill the refusals point at is named. Read the ledger's last score for the same skill so the delta is stated.

writes: the rubric row.

## Step 2

Score the axes and name the weakest: the trigger surface, the body shape and its token cost, the neighbour lines, the board hook and the shipped-surface rules. Run the ritual checks with the score - a quick start with no runnable command, an example no reader could verify, a test that cannot fail - and treat one as a failed axis however polished the prose reads.

writes: the scores.

## Step 3

Return the fix direction per weak axis, ordered by what a session loses if it is left: a broken trigger first, then a broken contract, then cost. Below the pass mark the report carries an ordered improvement plan, most severe first, for forge-skill-authoring to execute.

writes: the eval report.
