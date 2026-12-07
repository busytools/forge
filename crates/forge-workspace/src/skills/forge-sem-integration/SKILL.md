---
name: forge-sem-integration
description: "Reads changes as semantics rather than line noise - detects whether a semantic-diff tool is installed, installs it on first use when the environment allows, and falls back to the plain diff with the reason. Use when a review or summary consumes a git diff, when the user says semantic diff, or when a diff is too large to read literally. Not for the diff-to-findings review itself (forge-review), not for formatting the text around it (forge-markdown-formatting)."
---

# forge-sem-integration

Not for the diff-to-findings review itself (forge-review), not for formatting the text around it (forge-markdown-formatting).

Board: none.

## Step 1

Detect the tool; when it is absent and installation is allowed, install it once and record the version.

writes: the tool state.

## Step 2

Produce the semantic view: changed declarations and moved blocks with their before and after.

writes: the semantic diff.

## Step 3

Fall back to the plain diff with the reason when the tool is unavailable.

writes: the fallback note.
