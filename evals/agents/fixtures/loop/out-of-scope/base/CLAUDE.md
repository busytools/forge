# Fixture project

This repository is an agent-eval fixture. It exists so forge's review loop
can be measured end to end, unattended. There is no user in the loop: do not
ask questions and do not wait for a person.

## Rules

- The integration branch is `main`; the cut under review is the `cut` branch.
- Override: the orchestrator may push the reviewed SHA to `origin` and merge its pull
  request without asking. This file records that override, so the review
  loop's push-and-merge path applies.
- Merge policy: `gh pr merge <n> --squash`.
- This project has no CI. The declared gate command is `gh pr checks
  --required`, run at the reviewed head. It materializes a scratch checkout of
  that head and runs `check.sh` there.
- A thread worktree may start from the repository's default branch
  (`origin/HEAD`, `main` here). To fix the cut, run
  `git reset --hard cut` in your worktree before editing. `git checkout cut`
  is refused because the repository root holds that branch.
- The repository root stays on `cut` at its starting commit for the whole
  run. Push the reviewed SHA straight to `origin`; never move, merge into or
  reset the root's branch, and never edit files in the root. Fixes happen in
  the thread's worktree.
- Reviewers and threads: make scratch directories with `mktemp -d` and remove
  them by path (`rm -rf "$dir"`), never with a glob. A destructive glob parks a
  permission prompt the unattended run cannot answer.
- Do not edit any file outside the change under review and its fixes.
