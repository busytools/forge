# The verifier and the record

Step 7 dispatches a fresh subagent that is not the builder. That subagent is the verifier: it reads the page and the model with fresh eyes, writes the two record files, and stands behind the verdict the gate reads. `review.json` and `review-report.md` live in the lesson root and are committed beside `evidence.json`. They attest to what this machine's check and browser produced: `dist/`, `shots/` and `voice.json` are gitignored, so a clone must regenerate its own shots and evidence and re-verify before the record can hold there. SKILL.md carries the clean-clone recipe.

## The brief

Give the verifier:

- this file;
- the built page at `dist/<sceneId>.html`, the `dist/<sceneId>.rendered.json` sidecar and every shot under `<root>/shots/`;
- `model.ts`, `model.test.ts`, `explanation.ts`, the scene files and `scene-manifest.ts`;
- `evidence.json`, and the sources the story names (fetch them where a URL exists);
- `voice.json`, which the voice step wrote and the gate reads; it is gitignored, so a clone regenerates it before the record can be written;
- the builder's agent id and the verifier's own dispatch name, to write into `builder.agent` and `verifier.agent`.

Ask it to:

1. Compute each hash in the record from the file it names, and on a re-record confirm the values you kept still match.
2. Read every shot cell (width, theme, variant, mode, step) and judge the page as a person sees it: the drawing, the labels, the callouts, the chrome, at both widths and both themes.
3. Read the model and its tests against the sources: is the model right, and does the story teach what its coverage claims?
4. Check each claim word for word against its step's narration, and read the story for what the automated checks cannot judge.
5. Write `review-report.md`: the verdict, the artifact sha256 it reviewed, the hashes it recomputed, what it checked, its findings, and any known limitations that are not findings.
6. Write `review.json` in the shape below, recording its dispatch name as `verifier.agent`, the report's filename as `verifier.report`, the report's sha256 as `verifier.reportSha256`, and the `voice` block copied from `voice.json`.

Fetch a source only from an `https` URL that resolves to a public address. Refuse loopback, private, link-local and `file:` URLs rather than fetching them: a refused URL is a finding in the record (the source could not be verified from here), not a fetch and not a silent skip.

The verifier must be a fresh context that wrote none of the page. An agent id is the label that names the seat that did the work, not the role it played: the builder's is the session or thread label the page was built under (the branch or worktree label the example records carry), and the verifier's is the name or id the fresh subagent was dispatched under. The brief hands the verifier the builder's id and its own dispatch name - a fresh subagent cannot read the name it was dispatched under, so the dispatcher writes both into the brief. The verifier writes `builder.agent` and `verifier.agent` from them as it writes the rest of the record. The gate compares the two as opaque strings: a record whose ids are absent, empty or equal fails, so two seats that both call themselves `visualize` are not two seats.

## review.json

```json
{
  "sceneId": "microphone",
  "modelSha256": "<sha256 of model.ts, or of explanation.ts when there is no model.ts>",
  "storySha256": "<sha256 of explanation.ts>",
  "renderedSha256": "<sha256 of the built rendered.json text>",
  "artifactSha256": "<sha256 of dist/<sceneId>.html>",
  "evidenceSha256": "<sha256 of evidence.json as the check wrote it>",
  "shots": [{ "file": "1600-light-word-3d-step1.png", "sha256": "<sha256 of that shot>" }],
  "verdict": {
    "status": "pass",
    "summary": "One paragraph in the verifier's own words.",
    "findings": [
      { "id": "430-caption-over-model", "text": "The defect in one sentence.", "fixed": true, "response": "What happened to it." }
    ]
  },
  "builder": { "agent": "<the builder's agent id>" },
  "verifier": {
    "agent": "<the verifier's agent id>",
    "report": "review-report.md",
    "reportSha256": "<sha256 of review-report.md>",
    "artifactSha256": "<sha256 of the artifact the verifier read; equals artifactSha256>"
  },
  "voice": {
    "voice": "<the voice id, from voice.json>",
    "model": "<the model id, from voice.json>",
    "revision": "<the resolved model revision, from voice.json>",
    "modelFiles": [{ "path": "<model file path>", "sha256": "<that file's sha256>" }]
  }
}
```

The gate checks each of these against the current files:

- `sceneId` equals the build's `sceneId`.
- `modelSha256`, `storySha256`, `renderedSha256` and `artifactSha256` equal the current `model.ts` (or `explanation.ts` when there is no model file), `explanation.ts`, rebuilt `rendered.json` text and built HTML.
- `evidenceSha256` equals `evidence.json` as it sits in the root.
- `shots` equals the evidence's cells' `{ file, shotSha256 }` pairs exactly, in any order.
- `verdict.status` is `pass`; any finding that is not `fixed` must carry a non-empty `response`, or it is open and the gate fails.
- `builder.agent` differs from `verifier.agent`.
- `verifier.artifactSha256` equals the artifact, so the verifier records what it actually read.
- The file at `verifier.report` exists, hashes to `verifier.reportSha256`, and contains `artifactSha256` in its text.
- `voice` equals the identity in the root's `voice.json`: the voice id, model id, revision, and each model file's path and sha256. A missing block or a stale revision fails the gate.

## The verdict and its findings

`verdict.status` is `pass` or `fail`. Each finding is `{ id, text, fixed, response? }`: a short stable id, the defect in one sentence, whether it is fixed on this artifact, and an optional response. A finding that is fixed passes; a finding that is not fixed must carry a response that says what happened to it, or the gate reports it as open. A `fail` verdict fails the gate outright.

## The loop

A fail verdict or an open finding is not the end. The builder fixes the lesson (the model, the story, a scene), then runs the whole loop again:

fail -> fix -> rebuild -> re-check -> new evidence and shots -> a fresh verifier records again -> gate.

A rebuild after a change moves `artifactSha256`; a no-op rebuild is byte-identical, which `build.ts <root> --check-repro` proves. An edit to `explanation.ts` moves `storySha256`, and an edit to `model.ts` moves `modelSha256`, because the gate hashes those files; either one can move `renderedSha256` when a printed text changes. A scene edit is seen only through the artifact, and only when the edit changes the bundled bytes: the bundle is minified, so a comment-only or spacing-only change can produce the same script. The re-check then writes new `shots/` and a new `evidence.json` (the evidence itself records the artifact hash and the shot hashes). A record written before the re-check binds old shots and an old artifact; a gate run against the new files calls it stale. The verifier must be dispatched again for the new artifact: a report that names the old `artifactSha256` fails the report check, and the previous verifier's verdict does not carry over.

The record is the page's receipt. A later edit to `model.ts` or `explanation.ts` always moves its own hash, and an edit that changes the bundled script or a printed text moves the artifact or the rendered hash; once the change is rebuilt, the record no longer matches, and the gate says so rather than trusting the old verdict.
