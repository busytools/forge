---
name: forge-risk-classification
description: "Classifies a cut into a risk tier - low (text or docs), medium (a normal code cut), high (wire, store or shipped text) - and names the review axes the tier adds. Use at intake, when the user asks how risky this is, or when a spec needs its review plan. Not for the review itself (forge-review), not for a security rating (forge-harden)."
---

# forge-risk-classification

Not for the review itself (forge-review), not for a security rating (forge-harden).

Board: the risk class on the cut row.

## Step 1

Read the ask's touched surfaces.

writes: the surface list.

## Step 2

Assign the tier and the axes it adds.

writes: the tier and axis list on the row.

## Step 3

Re-tier when the diff grows a high surface.

writes: the updated tier.
