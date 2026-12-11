---
name: forge-design-review
description: "Reviews a rendered interface as a person sees it - every state, 1600 and 430 widths, contrast, target size, labels and the proof per state - and returns the measured delta. Use when the user says design review or check the states, or when a UI cut reaches its anchor review - the cut's thread runs it. Not for the code-level UI lenses (forge-ux-review), not for the accessibility standard alone (forge-accessibility)."
---

# forge-design-review

Not for the code-level UI lenses (forge-ux-review), not for the accessibility standard alone (forge-accessibility).

Board: the design findings on the row.

## Step 1

Open the rendered surface in the browser at 1600 and 430 and capture a screenshot per state.

writes: the screenshots.

## Step 2

Drive every state and name what it draws: idle, working with the row or item named, done, error, empty and unknown. Compare the result with the mock and the direction; a control that draws nothing while it works is a finding.

writes: the state table.

## Step 3

Measure contrast at 4.5:1 for text and 3:1 for boundaries, the target size under pointer: coarse, the labels, the visible focus and Back closing every overlay, at both widths.

writes: the deltas.

## Step 4

Return each finding with its evidence, a screenshot or a URL, and what a person sees.

writes: the review report.
