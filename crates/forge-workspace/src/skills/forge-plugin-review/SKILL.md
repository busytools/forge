---
name: forge-plugin-review
description: "Reviews a plugin or extension set in tiers - a quick branch gate, a standard PR score, a full release audit - scoped to the plugins a diff affects and the ones that depend on them. Use when a plugin tree changes, when the user says plugin review, or before a release that ships extensions. Not for one skill's quality (forge-skills-eval), not for hooks alone (forge-hooks-eval), not for the skill portfolio (forge-skill-portfolio-review)."
---

# forge-plugin-review

Not for one skill's quality (forge-skills-eval), not for hooks alone (forge-hooks-eval), not for the skill portfolio (forge-skill-portfolio-review).

Board: none.

## Step 1

Detect the tier and the affected set from the diff and the dependency records.

writes: the scope.

## Step 2

Run the tier's checks per plugin and per role.

writes: the check matrix.

## Step 3

Return the per-plugin table and the aggregate verdict.

writes: the verdict.
