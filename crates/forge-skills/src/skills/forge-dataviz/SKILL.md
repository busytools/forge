---
name: forge-dataviz
description: "Use this skill before writing any chart, graph, dashboard or data visualization - including a quick one - and whenever the user says chart, dashboard or data viz, or a UI cut contains data: it chooses the chart form for the data, the palette from the design system, accessibility and export, so visualizations read as one system. Not for a generic page layout (forge-ui-build), not for the design direction (forge-design-direction), not for general motion craft (forge-animate)."
---

# forge-dataviz

Not for a generic page layout (forge-ui-build), not for the design direction (forge-design-direction), not for general motion craft (forge-animate).

Board: the chart cut's evidence on the row.

## Step 1

Read the data's shape and the question the chart answers. Choose the form by the job: a stat tile or hero number when the story is one value, a bar for magnitude, a line for time, a diverging bar for polarity. Use one axis; two scales become two charts.

writes: the chart choice.

## Step 2

Apply the design system's palette in fixed order; colour follows the entity, never its rank. One hue light to dark for magnitude, two hues with a neutral middle for polarity, and status colours reserved and paired with an icon and label. Keep marks thin, axes hairline, a legend for two or more series and direct labels only where they fit.

writes: the chart spec.

## Step 3

Check colour-only meaning, contrast (3:1 for marks, 4.5:1 for text), the empty, loading and error states, a table view, keyboard and touch reach, and the theme's surface.

writes: the checks.

## Step 4

Add the hover layer: a crosshair on lines, a per-mark tooltip on bars, one readout listing every series. For chart motion, use forge-animate. Put filters in one row above the charts and hold the previous render while a refetch runs. Record the export and its destination.

writes: the export note.
