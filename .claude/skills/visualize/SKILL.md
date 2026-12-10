---
name: visualize
description: "Builds a step-through visual explanation (2D tactile or 3D) from a subject, with voice narration, a model-checked audit and a hash-bound review record. Use when the user asks to visualize, teach visually or show something in 2D or 3D; not for a prose explanation."
---

# visualize

Turns a subject into one self-contained HTML page: a 2D or 3D drawing, a voice narration, a handful of steps (five to seven is a good target; the story validator requires at least two), live readouts, a what-if variant and a try-it challenge. The page opens offline from `file://` under a strict CSP and loads nothing from outside itself.

## Prerequisites

- Node 24 or newer (`engines` in `package.json`).
- `npm ci` once in this folder; `node_modules/` and `.cache/` are gitignored.
- A Chrome or Chromium for the headless check. The check resolves `$CHROME_PATH` first, then the puppeteer cache, then `google-chrome`/`chromium` on `PATH` and the usual system installs; a missing browser fails by name and nothing is downloaded.
- Every `node voice/voice.ts` run resolves the Kokoro model revision from the Hugging Face API, so the API must be reachable, and loads the model from the Transformers.js cache, downloading only when the revision is new; the manifest records the revision and the model files' hashes.
- Run every command from this folder; a root is relative to it (`examples/<name>`).

## Before building

Have a short design exchange with the user: the subject, the mode (`2d`, `3d` or both), the depth (how far into the subject the steps go: an overview of the whole chain, or a level into the internals), and what the page must teach. Confirm before writing code. A page that explains a protocol, an architecture or a machine is in scope; a prose answer is not.

## Trust

A lesson directory is code at the developer's trust level, not data. The build loads `explanation.ts` and everything it imports, `model.ts` among them, and it loads `scene-manifest.ts` and everything that file imports, all in Node. Every other reader loads the lesson the same way: the check and the gate each run that build, the content audit runs inside it (`audit/cli.ts` loads `explanation.ts` on its own), and the voice step loads `explanation.ts` directly. All of this runs before any asset scan, so that code can read files, spawn processes or call the network. Only build a lesson you wrote, or read the lesson's modules as code before building it. The asset scan and the CSP protect the built page, not the host that builds it.

## What a page is

- One explanation directory under `examples/<name>/`:
  - `model.ts`: `simModel(params, variant, t?)`, pure, returning facts that carry units.
  - `explanation.ts`: the story (steps, variants, controls, telemetry, claims, coverage, sources, challenge).
  - `scenes.ts` and one scene file per mode: the drawing, built from the kit's primitives.
  - `scene-manifest.ts`: the Node-safe claim of which modes the page draws and which primitives each names.
  - `lexicon.json`: how technical terms are spoken.
  - `model.test.ts`: the model's own tests.
- Output: `dist/<sceneId>.html` (one self-contained page, with the script, the styles, the fonts and the voice clips inlined) and the `dist/<sceneId>.rendered.json` sidecar the build and the gate compare against. The check adds `shots/` and `evidence.json` under the root.

## The pipeline

1. Write `model.ts` and `model.test.ts`; run `node --test examples/<name>/model.test.ts`.
2. Write `explanation.ts`, the scenes and `scene-manifest.ts`. Read `references/authoring.md`, `references/director.md`, `references/engines.md`, `references/audit.md` (the audit rules the page must satisfy) and `references/look.md` first.
3. Draft build: `node build/build.ts examples/<name> --draft`. It runs the content audit and refuses a page whose words disagree with its model in any way the audit can see: an unbacked number, a claim off its step or false in a variant, an equation that does not re-do from its printed digits, incomplete coverage, an unsourced external fact, or a challenge already true.
4. Voice: `node voice/voice.ts examples/<name>`. It applies the lexicon, synthesizes with Kokoro, and writes `voice.json` (gitignored). The first run downloads the model once.
5. Final build: `node build/build.ts examples/<name>`. It requires a clip for every step and variant and checks each clip's text hash.
6. Check: `node check/check.ts examples/<name>`. It drives the page through every step, variant, mode and theme at 1600 and 430, keyboard and reduced motion, writes `shots/` and `evidence.json`, and fails on:
   - any console error, page error, compile error, runtime issue or failed load;
   - any request that is not the page's own file URL (a fragment on it is fine) or a `data:`/`blob:` URL;
   - a CSP violation, an axe-core accessibility violation, a keyboard navigation failure or a reduced-motion failure;
   - a mode switch that loses state, or a requested mode never reached;
   - a voice-led window that does not focus its part or does not revert to the step focus;
   - page text that differs from the rendered text: the state texts (telemetry included), and the DOM's own title, narration, callout and challenge text nodes;
   - telemetry that never updates, or a challenge that does not verify;
   - a touch target under 44 px, or the callout budget, separation or clearance from the chrome;
   - a scene that draws no content primitives in a cell: a reported zero, or no count reported at all.
7. Verifier: dispatch a fresh subagent, not the builder, with the brief in `references/review.md`, the shots, the model and the page. It reads the rendered steps and the model against the sources and writes `review.json` and `review-report.md` with its own agent id.
8. Gate: `node build/gate.ts examples/<name>`. It rebuilds, verifies the evidence against the artifact, and verifies the record against all of it. A stale hash, an open finding, a fail verdict, a missing or stale verifier report, or a verifier equal to the builder fails the gate. On a failure, follow the fix loop in `references/review.md`: fix, rebuild, re-check, re-record, re-verify.

## From a clean clone

`voice.json` and `shots/` are gitignored, so the committed `evidence.json`, `review.json` and `review-report.md` are the author machine's attestation: they were recorded against that machine's screenshots. A clone regenerates them before it can trust or extend the record:

1. `npm ci`.
2. `node voice/voice.ts examples/<name>` for each example. The first run resolves the Kokoro model revision from the Hugging Face API and downloads the model once into the Transformers.js cache. Every later run resolves the revision from the API again - the API must be reachable - and the cache only spares the model download.
3. `node build/build.ts examples/<name>` for each example. A `--draft` build needs no voice and runs the content audit on its own; the final build embeds the clips.
4. `node check/check.ts examples/<name>` for each example, which rewrites `shots/` and `evidence.json` from this machine's browser.
5. Dispatch a fresh verifier for each example, as pipeline step 7 runs it, to write `review.json` and `review-report.md` against the new artifact, evidence and shots; its brief includes the root's `voice.json`, whose four `voice` fields the record copies.
6. `node build/gate.ts examples/<name>` for each example.

The build is deterministic: a no-op rebuild against the same `voice.json` is byte-identical, which `build.ts <root> --check-repro` proves. The HTML artifact and the `dist/<sceneId>.rendered.json` sidecar it writes are therefore reproducible. The screenshot bytes that `evidence.json` hashes are not stable across machines, browsers or driver versions, so a clone's shots, evidence and record differ from the committed ones even when its artifact does not.

## Rules

- Every printed number is backed by the step and variant's model: a slot `{path}` or `{path:style}` resolving to a fact, a literal that matches a fact's value at its printed precision, an `allow` entry with a `why`, a source's `value`, or an illustrative phrase that appears in the same text (case is ignored) and carries the number as its own whole quantity, with the same value and unit. Facts carry units; `unit` (the default), `bare`, `words`, `about`, `atleast` and `atmost` are the slot styles.
- Every cause-and-effect sentence is a claim: its text appears word for word in its step's narration, and its test passes for every variant.
- Every printed equation is re-done from its printed digits by the arithmetic audit. Use the signs the audit reads: `+`, `-` (with a space after it), `x` or the multiplication sign, `/` or the division sign, and `mod`.
- Coverage names a source and at least four core topics; each is taught at a step or the challenge, or deferred with a `why` and, for a core topic, a mention in the about text. At least three quarters of the core topics are taught.
- The color lock holds: four structural tones, and the accents only for focus and invisible flows. See `references/look.md`.
- The page never uses `eval` or `new Function`; the shell calls the bundled functions. The build's asset scan fails a page that would load anything remote or navigate away: remote `src`, `href` or `srcset`, meta refresh, a remote `@import` or CSS `url()`, a remote dynamic import, `fetch`, `WebSocket`, `XMLHttpRequest`, an `audio` clip outside the page, a `location` assignment or navigation, `window.open`, `new Function` and `eval`. The CSP governs subresources but not a top-level navigation, so the scan checks the navigation sinks too, and the headless check launches with a host resolver that refuses an off-host hostname.
- The page is one file under the strict CSP in `build/csp.ts`; it opens from `file://` with no special browser flag.
- Voice: the lexicon maps a term to its spoken form; the spoken text (the lexicon pass plus the normalizer) is what is synthesized and hashed. A clip whose text hash differs from the rendered narration fails the final build.
- Write no em-dashes, en-dashes or curly quotes in any file. The repository's Unicode gate scans this folder.

## Commands

- `npm ci` installs the pinned dependencies.
- `npm run typecheck` runs `tsc --noEmit` over every TypeScript file in the folder (`app`, `audit`, `build`, `check`, `examples`, `kit`, `voice`; the generated fixtures are excluded).
- `node build/build.ts <root> [--draft] [--check-repro]`
- `node voice/voice.ts <root>`
- `node check/check.ts <root>`
- `node build/gate.ts <root>`
- `npm run examples-gate` runs the gate for every example, refusing one whose `voice.json` or shots are missing.
- `npm run gallery` builds the kit's parts page; `npm run gallery-check` opens it, asserts the color lock and that the planted structural accent fails.
- `npm run check-skill` checks this file's frontmatter and its trigger strings.
- `npm test` runs the test suite and then the skill check.
- `npm run faults` runs the content, build, check, gate and voice fault suites.

## Examples

- `examples/forge-architecture/`: how a turn flows through forge, 2D and 3D over one model and story.
- `examples/microphone/`: how a microphone becomes text, 3D only.
