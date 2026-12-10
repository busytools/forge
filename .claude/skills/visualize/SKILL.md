---
name: visualize
description: "Builds a step-through visual explanation (2D tactile or 3D) from a subject, with voice narration, a model-checked audit and a hash-bound review record. Use when the user asks to visualize, teach visually or show something in 2D or 3D; not for a prose explanation."
---

# visualize

Turns a subject into one self-contained HTML page: a 2D or 3D drawing, a voice narration, five to seven steps, live readouts, a what-if variant and a try-it challenge. The page opens offline from `file://` under a strict CSP and loads nothing from outside itself.

## Before building

Have a short design exchange with the user: the subject, the mode (`2d`, `3d` or both), the depth, and what the page must teach. Confirm before writing code. A page that explains a protocol, an architecture or a machine is in scope; a prose answer is not.

## What a page is

- One explanation directory under `examples/<name>/`:
  - `model.ts`: `simModel(params, variant, t?)`, pure, returning facts that carry units.
  - `explanation.ts`: the story (steps, variants, controls, telemetry, claims, coverage, sources, challenge).
  - `scenes.ts` and one scene file per mode: the drawing, built from the kit's primitives.
  - `lexicon.json`: how technical terms are spoken.
  - `model.test.ts`: the model's own tests.
- One output file: `dist/<sceneId>.html`, with the script, the styles, the fonts and the voice clips inlined.

## The pipeline

1. Write `model.ts` and `model.test.ts`; run `node --test examples/<name>/model.test.ts`.
2. Write `explanation.ts` and the scenes. Read `references/authoring.md`, `references/engines.md` and `references/look.md` first.
3. Draft build: `node build/build.ts examples/<name> --draft`. The content audit refuses a page whose numbers, claims, equations, coverage or sources disagree with the model.
4. Voice: `node voice/voice.ts examples/<name>`. It applies the lexicon, synthesizes with Kokoro, and writes `voice.json`. The first run downloads the model once.
5. Final build: `node build/build.ts examples/<name>`. It requires a clip for every step and variant and checks each clip's text hash.
6. Check: `node check/check.ts examples/<name>`. It drives the page through every step, variant, mode and theme at 1600 and 430, keyboard and reduced motion, writes `shots/` and `evidence.json`, and fails on any console error, external request, CSP violation, axe violation, missed callout, small touch target or DOM text that differs from the rendered text.
7. Verifier: dispatch a fresh subagent, not the builder, with the brief, the shots, the model and the page. It reads the rendered steps and the model against the sources and writes `review.json` and `review-report.md` with its own agent id.
8. Gate: `node build/gate.ts examples/<name>`. It rebuilds, verifies the evidence against the artifact, and verifies the record against all of it. A stale hash, an open finding, a fail verdict or a verifier equal to the builder fails the gate.

## Rules

- Every printed number is a slot (`{sim.<key>}`) bound to a model fact, resolved for that step and variant. A literal number is allowed only as an `allow` entry with a reason or a `sources[].value`. Facts carry units; `words`, `bare`, `about`, `atleast` and `atmost` are the slot styles.
- Every cause-and-effect sentence is a claim: its text appears word for word in its step's narration, and its test passes for every variant.
- Every printed equation is re-done from its printed digits by the arithmetic audit. Use the signs the audit reads: `+`, `-`, `x` or the multiplication sign, `/` or the division sign, and `mod`.
- Coverage names a source and at least four core topics; each is taught at a step or the challenge, or deferred with a reason the about text states. At least three quarters of the core topics are taught.
- The color lock holds: four structural tones, and the accents only for focus and invisible flows. See `references/look.md`.
- The page never uses `eval` or `new Function`; the shell calls the bundled functions. The build's asset scan fails a page that would load anything remote.
- The page is one file under the strict CSP in `build/csp.ts`; it opens from `file://` with no special browser flag.
- Voice: the lexicon maps a term to its spoken form; the spoken text is what is synthesized and hashed. A clip whose text hash differs from the rendered narration fails the final build.
- Write no em-dashes, en-dashes or curly quotes in any file. The repository's Unicode gate scans this folder.

## Commands

- `node build/build.ts <root> [--draft] [--check-repro]`
- `node voice/voice.ts <root>`
- `node check/check.ts <root>`
- `node build/gate.ts <root>`
- `node build/gallery.ts` renders the kit's parts.
- `npm test` and `npm run faults` run the kit's own tests and the planted faults.

## Examples

- `examples/forge-architecture/`: how a turn flows through forge, 2D and 3D over one model and story.
- `examples/microphone/`: how a microphone becomes text, 3D only.
