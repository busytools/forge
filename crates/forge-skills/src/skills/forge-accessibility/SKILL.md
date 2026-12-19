---
name: forge-accessibility
description: "Audits and remediates to WCAG 2.2 AA - axe, keyboard order, screen-reader names, contrast, zoom and focus - and names the automated check's limits. Use when the user says accessibility, WCAG or a11y audit, or when the design axis runs. Not for the touch-target rules alone (forge-touch-and-mobile), not for the visual review (forge-design-reviewer)."
---

# forge-accessibility

Not for the touch-target rules alone (forge-touch-and-mobile), not for the visual review (forge-design-reviewer).

Board: the accessibility result in the ledger.

## Step 1

Run the axe page test and read its result. Name what it did not cover; an automated pass proves only a subset.

writes: the automated result.

## Step 2

Check by hand: keyboard order with no trap; a visible focus indicator that sticky UI never hides; names, roles and announced dynamic state; landmarks and heading order; alt text; form labels with error association; 200 percent zoom and 320-wide reflow without loss; text scaling without truncation; reduced motion; and a single-pointer alternative for every drag. Measure text contrast at 4.5:1 and control and focus contrast at 3:1.

writes: the manual findings.

## Step 3

Return each with the remediation and the WCAG 2.2 AA criterion it violates.

writes: the axis report.
