---
name: forge-risk-classification
description: "Classifies a cut into a risk tier - low (text or docs), medium (a normal code cut), high (wire, store or shipped text) - and names the review axes the tier adds. Use at intake, when the user asks how risky this is, or when a spec needs its review plan. Not for the review itself (forge-review), not for a security rating (forge-harden)."
---

# forge-risk-classification

Not for the review itself (forge-review), not for a security rating (forge-harden).

Board: the risk class on the cut row.

## Step 1

Read the ask's touched surfaces: the crates, the wire types, the store rows, the shipped text, and anything deleted, moved or migrated. A cut that touches none of them reads low.

writes: the surface list.

## Step 2

Assign the tier and the axes it adds. Low is text, docs or tests alone; medium is a normal code cut; high is the wire, the store, shipped text, a credential surface or a destructive operation. Escalate one tier when the diff deletes or renames, crosses six or more files or three or more crates, or changes a type many callers import. A high tier adds the security, data, SRE and supply-chain axes and needs the user's look before merge; medium runs the review loop; low runs CI alone. A cut with no matching condition reads low.

writes: the tier and axis list on the row.

## Step 3

Re-tier when the diff grows a high surface, and record why; the move is upward unless the reason for a lower tier is stated. Never run two high-tier cuts in parallel, and a cut that fails twice in the same way drops to a narrower step before a third attempt.

writes: the updated tier.
