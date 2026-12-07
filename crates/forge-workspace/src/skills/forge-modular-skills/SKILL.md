---
name: forge-modular-skills
description: "Splits a skill that has grown past its bound into modules - a hub that holds the decision and the references, and one file per conditional body - while keeping the trigger surface on the hub. Use when a skill passes the 500-line bound or a body becomes hard to hold. Not for the first draft (forge-skill-authoring), not for the portfolio audit (forge-skill-portfolio-review)."
---

# forge-modular-skills

Not for the first draft (forge-skill-authoring), not for the portfolio audit (forge-skill-portfolio-review).

Board: none.

## Step 1

Find the conditional branches that can live in reference files: a body reached only on one track, a table only one step consults, a long example one case needs. The split targets are the branches, not the shared spine; a hub that carries two unrelated jobs is the defect the split exists to remove.

writes: the module plan.

## Step 2

Write the hub with the trigger surface and the file names; the description does not change in the split, so firing stays the same. The hub keeps the decision and one line naming each reference, and every reference is named one level deep - references do not name each other, so no chain has to be followed to reach a leaf.

writes: the hub.

## Step 3

Move the branches and check the hub alone is actionable. A reference that restates the hub, duplicated content between two references, or content two skills both need copied rather than owned once is a defect: the owner holds it and the other names it. A reference that grows past its own bound is a split candidate in turn, and no file carries a table of contents, which restates its own headings.

writes: the modules.
