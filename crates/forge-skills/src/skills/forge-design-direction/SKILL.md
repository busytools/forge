---
name: forge-design-direction
description: "Sets the visual direction for a page or component - a design question round that finds and offers design references, then the two-pass token plan, typography, layout, motion and restraint - before any markup is written. Use when the user says design this page, visual direction or make it look good, or when a UI cut opens. Not for the token architecture alone (forge-design-system), not for drawing the mock (forge-drawing-first), not for the review (forge-design-reviewer)."
---

# forge-design-direction

Not for the token architecture alone (forge-design-system), not for drawing the mock (forge-drawing-first), not for the review (forge-design-reviewer).

Board: the direction note, the design answers, the DESIGN.md and the mock link on the row.

## Step 1

Read the surface's purpose, its audience and what the project already holds: its DESIGN.md at the project root and its theme. Ask whether the project has a DESIGN.md or a theme; no is a fine answer. When a DESIGN.md exists, read its token tree and rules, check every colour pair against the contrast floors (4.5:1 for text, 3:1 for boundaries and focus) and its coverage against the question frontier below, and list each failing pair and each gap; its token tree and rules are the palette, type and rule source - build on it instead of replacing it, and a theme that exists stays the palette source.

writes: the intent note.

## Step 2

When there is no DESIGN.md, or the look is open, or the existing file leaves a failing pair or a gap, run the design questions as a question tree in rounds through AskUserQuestion. Ask the questions whose answers unlock the rest, 2-4 per call, each carrying 2-4 concrete options with a one-line description and the recommended option first, labelled "(Recommended)". Cover the whole frontier before any markup is written: mood, audience, density, dark or light, references, colour, type, layout, motion, accessibility, content and copy. Stop when no gap is left. When the user's words and an option's wording differ, the user's words win, and the values the user gave go into the DESIGN.md as given. A colour boundary the user stated (for example a destructive colour confined to one area) is never widened to another option's wording. A reference file supplies a candidate look, not the user's answers: ask the colour rules (accent, neutral text tiers, warning and destructive colours and where a destructive red may appear) and the copy rules (voice, case, verbs and one name per action) explicitly even when the reference appears to settle them.

Before offering options on a design-choice question, look online for available design references - collections of brand DESIGN.md files (an awesome-design-md style repository is one source), published design systems and style guides - with your web search or fetch tools, or by fetching the source directly. Read 2-4 candidates and summarise each as a compact HTML swatch block: palette swatches with hex values, type family and scale, surface and corner treatment. Put a round's candidates on one small self-contained HTML page (inline CSS only, no scripts, no external requests), open it in the session's browser and raise the tab with browser_hand_off; the question itself always goes through AskUserQuestion. When the session has no browser tools, put the same compact block in each option's preview as plain text - the ask card draws previews preformatted. Offer 2-3 candidates as options, or a mix, with the best fit first; when a DESIGN.md already exists, offer its look as the recommended first option and the fixes as options on the issue questions.

The user can mix and match: palette from one reference, type from another, surfaces or rules from a third. Merge the picks into one coherent set, resolve conflicts against the contrast floors (4.5:1 for text, 3:1 for boundaries and focus) and one spacing scale, and say what came from where.

Use each chosen reference's tokens and prose as the reference and credit the source it came from - name the collection and its licence when the source file carries no notice - and keep any licence notice it carries in the written DESIGN.md. Correct every colour pair that fails the contrast floors, naming the change and its ratio; the contrast floors, 44px targets under pointer: coarse and reduced motion still govern the build. Check state indicators at the 3:1 boundary floor too: a toggle knob, active segment or selected marker is measured against the surface it sits on, not only its label's text ratio. A helper line under a select or toggle is true for every option the control offers, or it changes with the option. If a reference cannot be fetched, ask the user to paste it; when no reference fits or none is reachable, write the DESIGN.md from the answers alone.

When the frontier is empty, write the project's DESIGN.md, or update the one that exists: correct every failing pair and fill every gap in that file in place, keep its original tokens, provenance and licence notice, and note what changed - never replace it. A new file gets a YAML token tree on top (colors, typography, spacing, radius, components), then the prose rules (Overview, Do's and Don'ts, Responsive behavior), with a provenance line naming the sources the look came from. The YAML tokens are the normative values; a gap the user leaves open takes a stated default. One DESIGN.md carries both the token tree and forge-learn-taste's rule sections below it; keep them.

writes: the design answers and the project DESIGN.md.

## Step 3

Write a compact two-pass plan from the DESIGN.md token tree or the theme: 4-6 colour roles, the type roles and density, the motion rules (one attention moment, plus motion that answers an action), a layout concept sketched in one line, and the principles that make this page specific to its subject. Every value comes from the DESIGN.md tokens or the theme, never from outside them. A sticky bar or footer sits in its own row outside the scrolling content, never over it: bottom padding alone does not stop content scrolling beneath it. For motion, use forge-animate, forge-choreograph, forge-gestures, forge-interrupt-ui and forge-design-eng. Review the plan against the brief and revise any part that would fall out of the same prompt for any similar page.

writes: the direction.

## Step 4

Name the opening element, make each structural device carry meaning, and number a sequence only when the content really is one. Name the anti-template choices and what the page must not look like. Spend the boldness in one place: one memorable element, everything around it quiet. The brief's own words win over any house preference, and the copy follows the direction - sentence case, plain verbs, one name per action.

writes: the restraint list.

## Step 5

Hand the direction, the DESIGN.md and the mock or build on. When the deliverable is a brand asset, a deck or a banner, invoke forge-brand, forge-slides or forge-banner and keep the direction as their bound.

writes: the hand-off.

## Motion and UI-quality family

For motion, choreography, gestures, interruption, motion performance, review, improvement,
removal or opportunity finding use forge-design-eng and forge-animate, then forge-choreograph,
forge-gestures, forge-interrupt-ui, forge-animation-performance, forge-review-animations,
forge-improve-animations, forge-remove-animations and forge-find-animation-opportunities; for
UI stress-testing and platform fit use forge-break-ui, forge-fix-layout-shift and
forge-mobile-native; for research, variants and taste use forge-ui-research, forge-prototype,
forge-learn-taste and forge-pick-ui-library; for Apple-style fluid UI use forge-apple-design;
for stack-specific work use forge-animate-expo and forge-write-swift.
