---
name: forge-ui-build
description: "Builds UI by composing the existing components first - semantic tokens, the project's component library, every interactive state drawn, and the shipped text-input control for text input. Use when the user says build the component, style this, or when a build slice is UI. Not for the design direction (forge-design-direction), not for the mock (forge-drawing-first), not for the review (forge-ux-review, forge-design-reviewer)."
---

# forge-ui-build

Not for the design direction (forge-design-direction), not for the mock (forge-drawing-first), not for the review (forge-ux-review, forge-design-reviewer).

Board: the build evidence on the row.

## Step 1

Read the approved direction, the mock, the component library and the shipped text-input control. Every text box uses that control; a new component is the last resort.

When the project has a DESIGN.md, its YAML token tree, when it has one, governs over the theme; its rules are the approved direction's values and bind every value, and its tokens bind where it has a tree (forge-design-direction writes it).

writes: the component plan.

## Step 2

Compose existing components with semantic markup. Every control has an accessible name, every field a visible label, with a helper line and an inline error where they apply, and every colour and type value comes from the DESIGN.md token tree when the project has one, else the theme tokens, never a raw value. A helper line under a control is true for every option or state the control shows, or changes with it. Icons come from one vector set at one stroke weight, never an emoji. Build a new component only when nothing fits, and make it reusable for the next page.

writes: the markup and styles.

## Step 3

Draw every state: idle, focus, working with the press acknowledged, done, error, disabled and empty. Press feedback uses `scale(0.97)` on `:active` over 100-160ms; hover motion is gated under `@media (hover: hover) and (pointer: fine)`; popovers and menus set `transform-origin` at their trigger; every animation ships its `prefers-reduced-motion` variant. See forge-animate and forge-design-eng. A control that does nothing visible when used, or that shows only on hover, is unfinished: a button whose label names an action draws its working, done or error state in place, or links to a named destination. A selected-state indicator (a toggle knob, an active segment or a selected marker) meets 3:1 against the surface it sits on.

Every overlay is pushed onto history so Back closes it; anything opened by a keyboard gesture has a visible door for touch; where a page saves changes, Save acknowledges in place and Discard restores the last saved values, never the sample defaults. A sticky bar or footer sits in its own row outside the scrolling content, never over it: no control sits beneath it at first paint or mid-scroll at either width (1600 and 430), and bottom padding alone does not stop the overlap. An opened inline panel scrolls its confirm and cancel controls into view so they are visible without scrolling further. A section nav whose active item follows the page makes every section active at least once across the scroll range at each width (1600 and 430).

writes: the state proofs.

## Step 4

Check touch, accessibility and the DESIGN.md token tree or the theme tokens. Lay the page out at the narrow width with no horizontal scroll, keep a 44px target under pointer: coarse, and confirm the text-input control is used for text input. Drive the interactive behaviours you built at 1600 and 430 before calling it done: the section nav through its scroll range, each opened panel's actions, keyboard focus through the main path, Save and Discard.

writes: the checks.
