---
name: forge-subagent-testing
description: "Tests a skill in a fresh subagent - the obvious task, the paraphrase and the unrelated task - without priming bias, and records whether the skill fired. Use inside the monthly portfolio review or when a trigger is in doubt. Not for editing the description (forge-skill-authoring), not for scoring quality (forge-skills-eval)."
---

# forge-subagent-testing

Not for editing the description (forge-skill-authoring), not for scoring quality (forge-skills-eval).

Board: the trigger results in the portfolio ledger.

## Step 1

Write the three cases before the subagent starts.

writes: the case list.

## Step 2

Run each case in a fresh session with the skill installed.

writes: the run records.

## Step 3

Record fired or not fired per case, with no retries inside the run.

writes: the ledger rows.
