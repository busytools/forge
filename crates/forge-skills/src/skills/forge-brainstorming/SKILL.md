---
name: forge-brainstorming
description: "Turns an idea into an agreed direction - explores intent, requirements, edge cases and non-goals with the user, offers a mock when a UI is involved, and stress-tests the direction with hard questions before anything is built. Use when the user says brainstorm, 'let's design', 'I have an idea', 'what should we build' or 'grill me', or when a thread opens a feature or refactor track. Not for writing the spec (forge-spec) or the plan (forge-writing-plans), not for building (forge-build)."
---

# forge-brainstorming

Not for writing the spec (forge-spec) or the plan (forge-writing-plans), not for building (forge-build).

Board: the cut row's direction note and open questions.

## Step 1

Read the brief and the user's words; state the problem, the intended outcome and the success criteria in one paragraph, separating what the user said from what you are assuming.

writes: the problem statement.

## Step 2

Explore requirements, edge cases, non-goals and existing behaviour with the user, one question at a time. When the ask spans independent subsystems, split it into separate cuts before refining details.

writes: the decision list.

## Step 3

Stress-test the direction: name two or three approaches with their trade-offs and your recommendation, the strongest objection, the failure mode and the cheaper alternative; drop what nothing needs.

writes: the open questions and their answers.

## Step 4

Write the design doc under `brainstorms/` as static HTML via forge-document (diagrams first) and hand it off with documents__hand_off using `reason`: what the person should do with it. For a UI change, OFFER to mock it up in HTML first and let the user opt in or out; when they take it, get their pick BEFORE planning the code. A static mockup goes under `mockups/` via forge-document and documents__hand_off with `reviewable: true` and `reason`: what the person should do with it; an interactive mockup goes through browser_hand_off.

writes: the design doc, the mockup and its hand-off.

## Step 5

Record the agreed direction and the open questions on the row. An approval covers the artifact presented: a direction approval is not approval of the spec or the plan.

writes: the row's direction note.
