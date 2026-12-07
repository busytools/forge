---
name: forge-git-platform
description: "Detects the project's git forge - GitHub, GitLab or Bitbucket - from the remote and any platform marker, and maps each command a procedure emits to that platform's own CLI. Use when a procedure opens a merge request, comments or reads repository metadata, or when the user says which platform or names a forge other than GitHub. Not for the review loop (forge-review), not for forge's own release flow, whose commands are fixed."
---

# forge-git-platform

Not for the review loop (forge-review), not for forge's own release flow, whose commands are fixed.

Board: none.

## Step 1

Read the remote URL, the platform marker files and the available CLI; name the platform, its CLI and its term for the review unit - pull request or merge request - and use that term in user-facing text.

writes: the platform finding.

## Step 2

Map the commands the procedure needs to that platform's form - issue view, list, create, close and comment, change request view, create, diff, merge and review, and repository metadata - and leave forge's own flow unchanged. When the platform has no standard CLI, use its REST endpoint or the web interface rather than inventing a command.

writes: the command map.

## Step 3

When the platform is unknown, stop and ask rather than assuming GitHub.

writes: the blocking question.
