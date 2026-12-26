---
name: forge-design-direction
description: "Sets the visual direction for a page or component - a design question round that finds and offers design references, then the two-pass token plan, typography, layout, motion and restraint - before any markup is written. Use when the user says design this page, visual direction or make it look good, or when a UI cut opens. Not for the token architecture alone (forge-design-system), not for drawing the mock (forge-drawing-first), not for the review (forge-design-reviewer)."
---

# forge-design-direction

Not for the token architecture alone (forge-design-system), not for drawing the mock (forge-drawing-first), not for the review (forge-design-reviewer).

Board: the direction note, the design answers, the DESIGN.md and the mock link on the row.

## Step 1

Read the surface's purpose, its audience and what the project already holds: its DESIGN.md at the project root and its theme (a theme config or token file, such as the `[client]` theme key in a forge project). Ask whether the project has a DESIGN.md or a theme; no is a fine answer. When a DESIGN.md exists, read its token tree, when it has one, and its rules, check every text token against the background it sits on, and every boundary and focus token against its surface, against the contrast floors (4.5:1 for text, 3:1 for boundaries and focus), check its coverage against the question frontier (the topic list in Step 2), and list each failing pair and each gap in the intent note, stating them to the user before the first question; its rules are the rule source and its token tree, when it has one, is the palette and type source - build on it instead of replacing it. Where no DESIGN.md token tree exists, the theme is the palette and type source; where a theme and a DESIGN.md token tree both exist, the DESIGN.md token tree governs, records where the palette came from, and wins where the two differ.

writes: the intent note.

## Step 2

When there is no DESIGN.md, the look is open (no DESIGN.md token tree, theme or approved mock settles it), or the existing file leaves a failing pair or a gap, run the design questions as a question tree in rounds through AskUserQuestion. Ask the questions whose answers unlock the rest, 2-4 per call, each carrying 2-4 concrete options with a one-line description and the recommended option first, labelled "(Recommended)". Cover the whole frontier before any markup is written: mood, audience, density, dark or light, references, colour, type, layout, motion, accessibility, content and copy. Stop when no gap is left or the user declines further questions; any gap the user declines to answer takes a default stated in the DESIGN.md. When the user's words and an option's wording differ, the user's words win, and the values the user gave go into the DESIGN.md as given unless they fail a contrast floor. A colour boundary the user stated (for example a destructive colour confined to one area) is never widened by wording from an option the user did not pick. A reference file supplies a candidate look, not the user's answers: ask the colour rules (accent, neutral text tiers, warning and destructive colours and where a destructive red may appear) and the copy rules (voice, case, verbs and one name per action) explicitly even when the reference appears to settle them.

Before offering options on a design-choice question, look online for available design references - collections of brand DESIGN.md files (an awesome-design-md style repository is one source), published design systems and style guides - with your web search or fetch tools, or with a shell fetch (`curl`) where you have one. Read 2-4 candidates and summarise each as a compact HTML swatch block: palette swatches with hex values, type family and scale, surface and corner treatment. Put a round's candidates on one small self-contained HTML page (inline CSS only, no scripts, no external requests): write it to a scratch file, serve it over localhost from a local static server (for example `python3 -m http.server`, run in a scratch directory), open its URL in the session's browser with `browser_navigate`, read the tab id with `browser_tabs list` and raise the tab with `browser_hand_off` (pass the tab id and a reason); the question itself always goes through AskUserQuestion. When the session has no browser tool family, or the hand-off raises no page, put the same fields in each option's preview as plain text (palette names with hex values, type family and scale, surface and corner treatment) - the ask card draws previews preformatted. Offer 2-3 candidates as options, or add one mixed candidate built from picks across references (the agent's picks) as another option, with the best fit first; every question keeps 2-4 options. When a DESIGN.md already exists, offer its look as the recommended first option within those 2-4, and on the issue questions - the questions covering the audit's failing pairs and gaps - ask which fixes to apply, apply them, and correct any pair that still fails the floors.

The user can mix and match: palette from one reference, type from another, surfaces or rules from a third. Merge the picks into one coherent set, resolve conflicts against the contrast floors (4.5:1 for text, 3:1 for boundaries and focus) and one spacing scale, and say what came from where.

Use each chosen reference's tokens and prose as the reference and credit the source it came from - name the collection and its licence when the source file carries no notice (for a single published design system or style guide, name that system or guide and the licence it carries) - and keep any licence notice it carries in the written DESIGN.md. Correct every colour pair that fails the contrast floors, naming the change and its ratio in the DESIGN.md; the contrast floors, 44px targets under pointer: coarse and reduced motion still govern the build, so write those rules into the DESIGN.md's Do's and Don'ts. Check state indicators at the 3:1 boundary floor too: a toggle knob, active segment or selected marker is measured against the surface it sits on, not only its label's text ratio. A helper line under a select or toggle is true for every option the control offers, or it changes with the option. If a known candidate cannot be fetched, ask the user to paste it once; when no reference fits or none is reachable, write the DESIGN.md from the answers alone.

When the frontier is empty, write the project's DESIGN.md, or update the one that exists: correct every failing pair and fill every gap in that file in place; keep its original token names and structure, provenance and licence notice, change a value only when it fails a floor or when the user or the brief names the new value, and note each change and its ratio - never replace it. A new file gets a YAML token tree on top (colors, typography, spacing, radius, components), an existing file without a YAML token tree gets one added above its rules, and the file then carries the prose rules (Overview, Do's and Don'ts, Responsive behavior), with a provenance line naming the sources the look came from, or stating that the file came from the answers alone when no reference was used. The YAML tokens are the normative values over the theme; a gap the user leaves open takes a stated default. One DESIGN.md carries the token tree, then the prose rules, then the rule sections forge-learn-taste defines (Surfaces, Color, Typography, Spacing & layout, Motion, Interaction, Copy); never replace or delete an existing section below the tree; add what a gap or rule needs to the matching section and leave its existing rules intact.

writes: the design answers and the project DESIGN.md.

## Step 3

Write a compact two-pass plan from the DESIGN.md token tree, or from the theme when no DESIGN.md token tree exists: 4-6 colour roles, the type roles and density, the motion rules (one attention moment, plus motion that answers an action), a layout concept sketched in one line, and the principles that make this page specific to its subject. Every value comes from the DESIGN.md tokens, or the theme when no DESIGN.md token tree exists, never from outside them. A sticky bar or footer sits in its own row outside the scrolling content, never over it: bottom padding alone does not stop content scrolling beneath it. For motion, use forge-animate, forge-choreograph, forge-gestures, forge-interrupt-ui and forge-design-eng. Review the plan against the brief and revise any part that would fall out of the same prompt for any similar page.

writes: the direction.

## Step 4

Name the opening element, make each structural device carry meaning, and number a sequence only when the content really is one. Name the anti-template choices and what the page must not look like. Spend the boldness in one place: one memorable element, everything around it quiet. The brief (the user's request or the cut brief) and the user's own words win over any house preference - the skills' own defaults; a value the brief names flows into the DESIGN.md, while the DESIGN.md tokens and the contrast floors still bound the build. The copy follows the direction - sentence case, plain verbs, one name per action.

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
