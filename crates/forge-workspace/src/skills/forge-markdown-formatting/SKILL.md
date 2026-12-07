---
name: forge-markdown-formatting
description: "Formats a document for clean diffs and readable text - one sentence per line where the project wraps, stable list markers, no unicode punctuation, and headings that carry the outline. Use when a spec, plan, report or skill is written or edited. Not for prose voice (the wording itself), not for code comments (the code style)."
---

# forge-markdown-formatting

Not for prose voice (the wording itself), not for code comments (the code style).

Board: none.

## Step 1

Check the punctuation gate: no em or en dash, no curly quotes.

writes: the clean text.

## Step 2

Wrap and structure for the diff: wrap at the project's width, preferring sentence then clause boundaries over arbitrary breaks, and never break inside inline code, a link, a URL or a bold span; tables, code blocks, headings, frontmatter and link definitions stay unwrapped; use stable markers and no trailing whitespace.

writes: the formatted file.

## Step 3

Check headings and links resolve: a blank line around every heading and before every list, ATX headings only, and a reference-style link when an inline one pushes a line past the width.

writes: the checked document.
