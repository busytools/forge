---
name: forge-slides
description: "Builds an HTML presentation - one deck with forge-design-system's tokens, a layout per slide kind, charts where data is shown and a presentable HTML export. Use when the user says deck, slides or presentation; when no format is named, use this HTML deck, and use forge-pptx only for a PowerPoint or .pptx file. Not for a PowerPoint or .pptx file (forge-pptx), not for a chart outside a deck (forge-dataviz), not for the app's page layout (forge-ui-build), not for the brand voice alone (forge-brand)."
---

# forge-slides

Not for a PowerPoint or .pptx file (forge-pptx), a chart outside a deck (forge-dataviz), the app's page layout (forge-ui-build), or the brand voice alone (forge-brand).

Board: none.

## Step 1

Read the deck's purpose, audience and the data it shows, and write an outline: one message per slide and the arc from the current state to the ask.

writes: the deck outline.

## Step 2

Apply the design system's tokens exclusively and pick a layout per slide kind: title, statement, comparison, data and close. Keep one idea per slide and no raw values.

writes: the slide markup.

## Step 3

Chart the data with forge-dataviz; one chart per data slide and a readable table behind it.

writes: the charts.

## Step 4

Check the export renders offline with its fonts and assets embedded, that keyboard and click both advance the slides with a progress mark, and that every slide reads at presentation size.

writes: the export proof.
