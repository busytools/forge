---
name: forge-plugin-review
description: "Reviews a plugin or extension set in tiers - a quick branch gate, a standard PR score, a full release audit - scoped to the plugins a diff affects and the ones that depend on them. Use when a plugin tree changes, when the user says plugin review, or before a release that ships extensions. Not for one skill's quality alone (maintainer work outside the shipped skills), not for hooks alone (forge-hooks-eval), not for evaluating the shipped skill set itself (maintainer work outside the shipped skills)."
---

# forge-plugin-review

Not for one skill's quality alone (maintainer work outside the shipped skills), not for hooks alone (forge-hooks-eval), not for evaluating the shipped skill set itself (maintainer work outside the shipped skills).

Board: none.

These steps are for a project's own plugin or extension set; never audit or edit a person's user-scope plugins.

## Step 1

Detect the tier and the affected set from the diff and the dependency records: the plugins the diff touches, plus the ones that depend on them, which take the lighter checks. A plugin that is both affected and related is counted as affected. When the diff is unavailable, the review falls back to the whole set and says so.

writes: the scope.

## Step 2

Run the tier's checks per plugin and per role: the branch gate reads structure and schema, the standard PR pass adds the quality scores (skill quality, hook security, test adequacy), and the release audit reads the whole set for cross-plugin coupling, token budget and duplication.

writes: the check matrix.

## Step 3

Return the per-plugin table and the aggregate verdict: pass, pass with warnings, or fail. A result under the tier's threshold is a fail rather than a warning, and the verdict names the plugins that carried it.

writes: the verdict.
