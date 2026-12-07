---
name: forge-pytest-config
description: "Sets up or audits a Python test suite's pytest configuration - one config source, shared fixtures with explicit scope, the markers the suite uses, and a CI invocation that runs the same selection locally. Use when a Python project has no pytest config, when fixtures or markers duplicate, or when the user says pytest setup. Not for judging test quality (forge-testing-quality-standards), not for the coverage verdict (forge-test-review)."
---

# forge-pytest-config

Not for judging test quality (forge-testing-quality-standards), not for the coverage verdict (forge-test-review).

Board: none.

## Step 1

Inventory every config location and the test layout; keep one config source, with the discovery patterns, the marker list and strict markers so a typo'd marker fails rather than passing silently.

writes: the config inventory.

## Step 2

Define the shared fixtures with their scopes and the markers the suite uses; keep fixtures in the shared conftest, add an autouse isolation fixture, and allow no shared mutable state.

writes: the fixture and marker list.

## Step 3

Write the CI invocation that matches the local command exactly - same selection, same environment - and the coverage settings when coverage is a gate.

writes: the CI step.

## Step 4

Check a fresh checkout runs the same selection.

writes: the run proof.
