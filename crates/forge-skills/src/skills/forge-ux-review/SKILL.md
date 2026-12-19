---
name: forge-ux-review
description: "Reviews a UI against the web interface guidelines - interaction, forms, copy, motion and accessibility - with file and line findings. Use when the user says review my UI, review UX or check accessibility, or when the review selects the design axis. Not for the rendered-state proof (forge-design-reviewer), not for the WCAG remediation (forge-accessibility)."
---

# forge-ux-review

Not for the rendered-state proof (forge-design-reviewer), not for the WCAG remediation (forge-accessibility).

Board: the design axis result in the ledger.

## Step 1

Read the changed markup and styles.

writes: the surface list.

## Step 2

Check the interaction, form, copy, motion, layout, typography and navigation guidelines, and keep the findings at file and line: visible labels and inline errors with a recovery path; loading, disabled and success feedback; one name for an action through its whole flow; errors that state the cause and the fix; empty states that invite the next action; reduced motion and interruptible animation; no horizontal scroll at the narrow width; reserved space so nothing jumps; one type scale and a readable line length; predictable Back that restores state; and no control that exists only on hover. Point motion findings at forge-review-animations, forge-interrupt-ui and forge-animation-performance.

writes: the findings.

## Step 3

Return each with its location, the user impact and the severity.

writes: the axis report.
