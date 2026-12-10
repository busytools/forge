# The verifier and the record

Step 7 dispatches a fresh subagent that is not the builder. That subagent is the verifier: it reads the page and the model with fresh eyes, writes the two record files, and stands behind the verdict the gate reads. `review.json` and `review-report.md` live in the lesson root and are committed beside `evidence.json`; `dist/`, `shots/` and `voice.json` are gitignored.

## The brief

Give the verifier:

- this file;
- the built page at `dist/<sceneId>.html`, the `dist/<sceneId>.rendered.json` sidecar and every shot under `<root>/shots/`;
- `model.ts`, `model.test.ts`, `explanation.ts`, the scene files and `scene-manifest.ts`;
- `evidence.json`, and the sources the story names (fetch them where a URL exists).

Ask it to:

1. Compute each hash in the record from the file it names, and on a re-record confirm the values you kept still match.
2. Read every shot cell (width, theme, variant, mode, step) and judge the page as a person sees it: the drawing, the labels, the callouts, the chrome, at both widths and both themes.
3. Read the model and its tests against the sources: is the model right, and does the story teach what its coverage claims?
4. Check each claim word for word against its step's narration, and read the story for what the automated checks cannot judge.
5. Write `review-report.md`: the verdict, the artifact sha256 it reviewed, the hashes it recomputed, what it checked, its findings, and any known limitations that are not findings.
6. Write `review.json` in the shape below, recording its own agent id as `verifier.agent`, the report's filename as `verifier.report`, and the report's sha256 as `verifier.reportSha256`.

The verifier must be a fresh context that wrote none of the page. Its agent id goes in `verifier.agent`; the builder records its own id in `builder.agent`; the gate refuses a record where the two are equal.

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

## The verdict and its findings

`verdict.status` is `pass` or `fail`. Each finding is `{ id, text, fixed, response? }`: a short stable id, the defect in one sentence, whether it is fixed on this artifact, and an optional response. A finding that is fixed passes; a finding that is not fixed must carry a response that says what happened to it, or the gate reports it as open. A `fail` verdict fails the gate outright.

## The loop

A fail verdict or an open finding is not the end. The builder fixes the lesson (the model, the story, a scene), then runs the whole loop again:

fail -> fix -> rebuild -> re-check -> new evidence and shots -> a fresh verifier records again -> gate.

Every rebuild moves `artifactSha256`, because the HTML is built again. An edit to `explanation.ts` moves `storySha256`, and an edit to `model.ts` moves `modelSha256`; either one can move `renderedSha256` when a printed text changes, and a scene edit moves only the artifact, since the scene is bundled into the HTML. The re-check then writes new `shots/` and a new `evidence.json` (the evidence itself records the artifact hash and the shot hashes). A record written before the re-check binds old shots and an old artifact; a gate run against the new files calls it stale. The verifier must be dispatched again for the new artifact: a report that names the old `artifactSha256` fails the report check, and the previous verifier's verdict does not carry over.

The record is the page's receipt. Any later edit to the model, the story or a scene changes what the build produces; once that is rebuilt, the record's hashes no longer match, and the gate says so rather than trusting the old verdict.
