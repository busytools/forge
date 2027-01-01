---
name: forge-document
description: "The project document format, location, skeletons and anchor contract for a cut's documents - brief, brainstorm, spec, plan, decision journal, report, round hand-off, mockup. Documents for a cut's hand-off or record follow this skill; a skill with its own stated output (forge-improve-animations' animation-plan directory, under `plans/` or `animation-plans/` when `plans/` already exists for something else; a forge-fix-layout-shift report at out/layout-shift/<label>/report.md) keeps its own path and format. Use before writing or handing off a project document - even when the document holds a spec or a plan, whose content is forge-spec's or forge-writing-plans' while its file format, location and anchors are this skill's - and when asked where a document goes or how to structure one. Not for drafting the spec content (forge-spec), not for the plan steps (forge-writing-plans)."
---

# forge-document

Not for the spec content (forge-spec) or the plan steps (forge-writing-plans); a spec or plan document still takes its file format, location and anchors from this skill. This skill carries the format, location and anchors for a cut's documents - brief, brainstorm, spec, plan, decision journal, report, round hand-off, mockup. Documents for a cut's hand-off or record follow this skill; a skill with its own stated output (forge-improve-animations' animation-plan directory, under `plans/` or `animation-plans/` when `plans/` already exists for something else; a forge-fix-layout-shift report at `out/layout-shift/<label>/report.md`) keeps its own path and format.

Board: none.

## Step 1 - Where it goes

The project's documents directory is the one the system prompt names. Create the kind folder if it is missing (`mkdir -p`), write the file at its absolute path under that directory as `<kind>/YYYY-MM-DD-<slug>.html`, and hand it off with `documents__hand_off` (pass `reviewable: true` when the reader should review it), passing the path relative to that directory (e.g. `specs/2026-12-20-slug.html`; the hand-off resolves cwd first, then the project documents directory) and `reason` (required), what the person should do with it. Kinds: `briefs/`, `brainstorms/`, `specs/`, `plans/`, `reports/`, `decisions/`, `mockups/`. A design doc goes to `brainstorms/`; `mockups/` holds HTML visual specimens (static mockups), not design prose. Three named exceptions: `decisions/YYYY-MM-DD-<slug>-decisions.html` (forge-decision-journal), `reports/YYYY-MM-DD-<slug>-prompt.md` (forge-ui-research, plain-text prompt) and `reports/agent-portfolio-ledger.md` (the monthly agent portfolio review ledger, a plain-text note). Two skills with their own stated output keep their own path and format instead: forge-improve-animations writes its plan files under `plans/` (or `animation-plans/` when `plans/` already exists for something else), and forge-fix-layout-shift writes its report at `out/layout-shift/<label>/report.md`.

## Step 2 - Format

One self-contained static HTML file: inline SVG, optional inline CSS, `data:` URIs only; no scripts, no remote fetches, no sibling assets. The viewer ships the design layer for the `d-*` classes, so the template `references/document-template.html` beside this skill uses them and needs no author CSS. Author CSS is optional: the design layer renders each class from the app's tokens, and author CSS, when present, is inline and follows the design layer and wins. Start from the template (header band, TLDR block, anchor attributes, table, figure and code blocks). Markdown is only for notes whose content is plain text; hand-over notes stay in the memory directory. An interactive page (a mockup you drive, a live app) goes to `browser_hand_off`, not `documents__hand_off`.

Vocabulary (every class is styled by the viewer's design layer from the one theme): root `d-doc`; header `d-kicker`, `d-lede`, `d-meta`, `d-pill`; summary `d-tldr`, `d-eyebrow`, `d-facts`; stats `d-kpis`, `d-kpi`; section `d-section`, `d-claim`; blocks `d-cols`, `d-callout` (`info`, `warn`, `decision`, `ok`), `d-steps`, `d-step`, `d-table`, `d-figure`, `d-code`, `d-tag`; SVG diagram classes `d-node`, `d-node-a`, `d-arrow`, `d-arrow-head`, `d-text`, `d-label`.

## Step 3 - Structure, not prose

Every content section (not the header band or the TLDR block) opens with a one-line claim (`d-claim`) and carries at least one structured block: `d-kpis`, `d-callout`, `d-steps`, `d-cols`, `d-table`, `d-figure` or `d-code`. Prose paragraphs run two sentences or fewer. A wall of prose in a document is a defect.

## Step 4 - First screen

Every document except a plain-text note, a ledger file or a reviewer report opens with its TLDR block: 2-4 lines plus a fact list (`d-facts`) saying what this is, what changes and what the reader decides or does next. The template carries it as `<section class="d-tldr">` with its `<dl class="d-facts">` list; the skeleton lines below write `TLDR table` for this same block. Reviewer reports (the forge-readiness-reviewer and forge-comprehension-reviewer reports) follow their own templates and are exempt like ledgers. Refresh the TLDR at the top each round: the document is the settled set; in-flight discussion and explanations stay in chat.

## Step 5 - Anchors

Put `data-anchor="<stable-slug>"` on every section, paragraph, list item, figure, table, SVG `<g>` and `<text>` a reader may comment on; keep keys stable across revisions. The viewer re-attaches a comment by key first, then by the element's text; a missing key still falls back to text.

## Step 6 - Skeletons

- Brief: TLDR table / ASK (the user's words, dated) / What the user gets / Acceptance criteria (outcome level) / Scope boundary / Non-goals / Constraints / Thread owns (what the thread decides and delivers - the design, the plan, the code and the review).
- Brainstorm or design (goes to `brainstorms/`): TLDR / What the user asked / What happens today (diagram) / Direction (options table, recommendation) / Agreed decisions (dated) / Out of scope / Success criteria.
- Spec: TLDR table / Problem / Users and outcome / Agreed direction (dated) / Acceptance criteria (each with its proving test or command) / Non-goals / Target scope and file boundary / Blast radius table (when >3 files or 2 crates) / Risks / Blocking open questions. Split child specs under the main spec as the index when detail does not fit one sitting.
- Plan: TLDR table / Global constraints (verbatim) / Settled decisions / Task index table (Task | Files | Proves | Commit | Parallel) / Tasks (Task N: Files, Consumes, Produces, steps with code and acceptance) / Risks and rollback / Review focus. No boilerplate, no checkboxes.
- Report: TLDR / verdict table (What changes | What stays | What I need from you) / Findings ranked with reproduction or evidence / Recommendations table / What I read and skills used / Limits. Retro: Findings then Recommendations.
- Round hand-off report: a long-running multi-round thread (a trim or port loop) writes one at the end of each round, when it reports back, under `reports/` for the user's review. It is distinct from the forge-handoff note, which stays in the project memory directory in its own shape. Skeleton: TLDR / This round entails / Done / Removed / Decisions settled / Deferred to next rounds / Recommended next round.
- Decision journal: TLDR table / title + row id, date, base and head / append-only `D1..Dn` (Decision, Alternatives considered, Reason, Reopens if + owner, Status).
- Plan audit: the forge-readiness-reviewer and forge-comprehension-reviewer reports' own tables, following their own templates and exempt from the TLDR block like ledgers; forge-readiness-reviewer also checks the TLDR block exists and, for a plan, the task index table.
- Mockup: an HTML visual specimen (a static mockup) goes to `mockups/`; a thread's brainstorm or UI stage writes it, and it carries no design prose - the design doc and its decisions live in `brainstorms/`. Skeleton: TLDR block, then the visual itself, with the anchors a viewer comments on.
- Ledger: the board row detail is canonical; a file ledger only where evidence volume needs one, under `reports/`, with no fixed headings.

## Step 7 - Visual triggers (automatic, never wait to be asked)

- Brainstorm or design doc (`brainstorms/`) and static mockup (`mockups/`): HTML with diagrams first (a `d-figure` with `d-node`, `d-node-a`, `d-arrow`, `d-arrow-head`, `d-text` and `d-label`; today vs proposed, flow, state); minimal text, never prose in boxes.
- Spec: a diagram for any flow, state machine, schema or architecture change (a `d-figure` with the same diagram classes); a before/after structure diagram when crates or ownership move; a blast-radius table (`d-table`) when >3 files or 2 crates change; TLDR table always (`d-tldr` with `d-facts`).
- Plan: a task/commit map (`d-table` or `d-steps`) when 3+ tasks or parallel slices; TLDR table always; no extra visual for a one-slice plan.
- Report: verdict table (`d-table`) always; a diagram (`d-figure`) when findings trace a mechanism (race, flow, fan-out); before/after table (`d-table`) when comparative; full-structure view for architecture reports.
- Round hand-off report: a long-running multi-round thread (a trim or port loop) writes it under `reports/` at the end of each round, when it reports back, for the user's review - a small "this round" status table plus Done / Removed / Deferred lists; the forge-handoff note is separate and stays in the project memory directory in its own shape.
- Brief and decision journal: structured text under their fixed headings, no diagram needed; a ledger file under `reports/` has no fixed headings and needs no diagram.
