---
name: forge-design-system
description: "Defines token architecture - primitive, semantic and component tokens on the one theme - and the component specs a page composes. Use when the user says design tokens, theme or component spec, or when a UI build needs the token set. Not for the visual direction (forge-design-direction), not for building the component (forge-ui-build)."
---

# forge-design-system

Not for the visual direction (forge-design-direction), not for building the component (forge-ui-build).

Board: the token change on the row.

## Step 1

Read the `[client]` theme key and every existing token. The theme is the single palette and type source where no DESIGN.md token tree exists; no page carries its own.

When the project has a DESIGN.md, read its YAML token tree, when it has one, first - it governs over the theme - and build the three layers on the tree when it has one, else on the theme; its rules always apply (forge-design-direction writes it).

writes: the token inventory.

## Step 2

Define the three layers: primitive values, semantic purposes, then component tokens. Name each token's purpose, keep spacing, radius and type on one scale, and let a component reference only the semantic layer, never a raw value.

writes: the token set.

## Step 3

Write the component specs the page composes: variants, sizes, and every state (default, hover, focus, active, disabled, loading, error) with its token values. Motion tokens: easing curves are `cubic-bezier(0.23, 1, 0.32, 1)` for UI ease-out, `cubic-bezier(0.77, 0, 0.175, 1)` for on-screen ease-in-out and `cubic-bezier(0.32, 0.72, 0, 1)` for drawers; durations are press feedback 100-160ms, tooltips and small popovers 125-200ms, dropdowns and selects 150-250ms, modals and drawers 200-500ms, and UI motion under 300ms except documented modals, drawers, sheets and toasts. The craft detail and spring configs live in forge-animate and forge-design-eng. Record the contrast pair each text and control token must meet: 4.5:1 for text, 3:1 for boundaries and focus.

writes: the specs.

## Step 4

Scan the page for raw values and one-off styles outside the token set and return each with the token that should replace it.

writes: the token audit.
