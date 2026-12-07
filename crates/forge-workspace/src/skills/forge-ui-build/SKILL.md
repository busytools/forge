---
name: forge-ui-build
description: "Builds UI by composing the existing components first - semantic tokens, the project's component library, every interactive state drawn, and the shipped text-input control for text input. Use when the user says build the component, style this, or when a build slice is UI. Not for the design direction (forge-design-direction), not for the mock (forge-drawing-first), not for the review (forge-ux-review, forge-design-review)."
---

# forge-ui-build

Not for the design direction (forge-design-direction), not for the mock (forge-drawing-first), not for the review (forge-ux-review, forge-design-review).

Board: the build evidence on the row.

## Step 1

Read the approved direction, the mock, the component library and the shipped text-input control. Every text box uses that control; a new component is the last resort.

writes: the component plan.

## Step 2

Compose existing components with semantic markup. Every control has an accessible name, every field a visible label, with a helper line and an inline error where they apply, and every colour and type value comes from the theme tokens, never a raw value. Icons come from one vector set at one stroke weight, never an emoji. Build a new component only when nothing fits, and make it reusable for the next page.

writes: the markup and styles.

## Step 3

Draw every state: idle, focus, working with the press acknowledged, done, error, disabled and empty. A control that does nothing visible when used, or that shows only on hover, is unfinished.

writes: the state proofs.

## Step 4

Check touch, accessibility and the theme tokens. Lay the page out at the narrow width with no horizontal scroll, keep a 44px target under pointer: coarse, and confirm the text-input control is used for text input.

writes: the checks.
