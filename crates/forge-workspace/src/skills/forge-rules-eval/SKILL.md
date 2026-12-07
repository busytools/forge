---
name: forge-rules-eval
description: "Evaluates a rules directory against a fixed rubric - frontmatter validity, glob specificity, actionable content, organization and token efficiency - and returns the score with the fixes. Use when rules change, when the user says review the rules, or when a rule is proposed. Not for a skill's description (forge-skills-eval), not for shipped agent definitions (forge-plugin-review)."
---

# forge-rules-eval

Not for a skill's description (forge-skills-eval), not for shipped agent definitions (forge-plugin-review).

Board: none.

## Step 1

Scan the rules and validate each one's frontmatter and globs.

writes: the rule inventory.

## Step 2

Score the five categories and name the weakest.

writes: the scores.

## Step 3

Return each fix with the rule's path and the category it repairs.

writes: the findings.
