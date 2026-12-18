---
name: forge-rules-eval
description: "Evaluates a rules directory against a fixed rubric - frontmatter validity, glob specificity, actionable content, organization and token efficiency - and returns the score with the fixes. Use when rules change, when the user says review the rules, or when a rule is proposed. Not for a single skill's description alone (maintainer work outside the shipped skills), not for shipped agent definitions (forge-plugin-review); evaluating the shipped skill set is maintainer work outside the shipped skills."
---

# forge-rules-eval

Not for a single skill's description alone (maintainer work outside the shipped skills), not for shipped agent definitions (forge-plugin-review); evaluating the shipped skill set is maintainer work outside the shipped skills.

Board: none.

These steps are for a project's own rules directory; never a person's user-scope rules.

## Step 1

Scan the rules and validate each one's frontmatter and globs. The only fields that load are a description and a list of path globs: a rule with no path list is unconditional and applies everywhere, every glob is quoted so the frontmatter parses, and a field name borrowed from another tool's schema is flagged as non-compliant. A syntax error or an unquoted glob blocks the report before any score.

writes: the rule inventory.

## Step 2

Score the five categories and name the weakest: frontmatter validity, glob specificity, actionable content, organization and token efficiency. Read the globs for intent (a pattern that matches everything scopes nothing), the content for what a session can act on (guidance rather than description, one topic, no contradiction with a sibling rule), and the directory for descriptive names and existing symlink targets.

writes: the scores.

## Step 3

Return each fix with the rule's path and the category it repairs; a rule in the lowest band carries at least one concrete corrective action rather than a score alone.

writes: the findings.
