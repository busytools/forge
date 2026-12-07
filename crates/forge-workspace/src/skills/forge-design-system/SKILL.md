---
name: forge-design-system
description: "Defines token architecture - primitive, semantic and component tokens on the one theme - and the component specs a page composes. Use when the user says design tokens, theme or component spec, or when a UI build needs the token set. Not for the visual direction (forge-design-direction), not for building the component (forge-ui-build)."
---

# forge-design-system

Not for the visual direction (forge-design-direction), not for building the component (forge-ui-build).

Board: the token change on the row.

## Step 1

Read the `[client]` theme key and every existing token. The theme is the single palette and type source; no page carries its own.

writes: the token inventory.

## Step 2

Define the three layers: primitive values, semantic purposes, then component tokens. Name each token's purpose, keep spacing, radius and type on one scale, and let a component reference only the semantic layer, never a raw value.

writes: the token set.

## Step 3

Write the component specs the page composes: variants, sizes, and every state (default, hover, focus, active, disabled, loading, error) with its token values. Record the contrast pair each text and control token must meet: 4.5:1 for text, 3:1 for boundaries and focus.

writes: the specs.

## Step 4

Scan the page for raw values and one-off styles outside the token set and return each with the token that should replace it.

writes: the token audit.
