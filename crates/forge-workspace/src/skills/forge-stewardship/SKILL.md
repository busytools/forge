---
name: forge-stewardship
description: "Use this skill before finishing any change that touched code: it applies the stewardship bar - write for the reader who inherits it, improve what you touch, fix the small defect in front of you, keep cleanup outside the change in its own commit - and it fires when a build or review notices stale docs, a confusing name or dead code, or the user says leave it better. Not for widening the cut's scope (the cut's plan), not for the review axes (forge-review)."
---

# forge-stewardship

Not for widening the cut's scope (the cut's plan), not for the review axes (forge-review).

Board: none.

## Step 1

When something in reach is stale, confusing or dead, record the small fix; take the stewardship-moment checklist - confusing code, a stale document, a typo or dead code, a clever abstraction, writing for yourself rather than the reader - and act on the first that fires.

writes: the stewardship note.

## Step 2

Decide whether it belongs to the cut; anything outside its scope goes in its own commit or an issue, and a regression test rides with the fix it guards.

writes: the disposition.

## Step 3

Rewrite what you touch as a reader with no context would need it; before an abstraction, require three concrete uses, apply the seven-iteration test, and prefer the choice easier to change later. Over-commenting obvious code and performative documentation are not stewardship.

writes: the improved text.

## Step 4

Record what changed where the cut's decisions are kept.

writes: the decision note.
