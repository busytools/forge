---
name: forge-sem-integration
description: "Reads changes as semantics rather than line noise - detects whether a semantic-diff tool is installed, installs it on first use when the environment allows, and falls back to the plain diff with the reason. Use this skill whenever a review or summary consumes a git diff, the user says semantic diff, or a diff is too large to read literally; invoke it before reading the diff. Not for the diff-to-findings review itself (forge-review), not for formatting the text around it (forge-markdown-formatting)."
---

# forge-sem-integration

Not for the diff-to-findings review itself (forge-review), not for formatting the text around it (forge-markdown-formatting).

Board: none.

## Step 1

Detect the tool once per session and cache the result; when it is absent and installation is allowed, install it once with the person's consent and record the version.

writes: the tool state.

## Step 2

Produce the semantic view: changed declarations and moved blocks with their before and after. Both paths normalise to the same entity shape - name, kind, change type and file - so a consumer reads either one alike.

writes: the semantic diff.

## Step 3

Fall back to the plain diff with the reason when the tool is unavailable; it still distinguishes added, modified, deleted and renamed, but say that the view is file-level rather than entity-level, and trace callers of a changed entity by search when the impact view is asked for.

writes: the fallback note.
