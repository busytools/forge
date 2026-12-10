# Authoring an explanation

A page is a model, a story and one or two scenes. The model computes; the story narrates; the scenes draw.

## The model (`model.ts`)

`simModel(params, variant, t?)` is pure: no DOM, no clock, no randomness, no I/O. It returns a flat record of facts:

```ts
return {
  frames: { value: 3 + 2 * calls, unit: "frames" },
  roundTrips: { value: calls + 1, unit: "count" },
};
```

Every fact carries a unit from the `Unit` union and may carry a precision. `t` is the elapsed seconds for a cyclic subject; a static subject ignores it. Write `model.test.ts` against a separately written reference and the relations the story will claim: direction, monotonicity, edge cases, no NaN, and the challenge's reachability.

## The story (`explanation.ts`)

The default export is `{ simModel, story }`. The story:

- `title`, `about`, `sceneId`, `modes` (`["2d"]`, `["3d"]` or both).
- `variants`: named parameter presets; their `defaults` are the variant-controlled keys.
- `controls`: the sliders in the tune drawer (`id`, label, min, max, step, unit).
- `telemetry`: the quiet readouts, each a `format(sim, params, variant)`.
- `steps`, numbered from 1 and contiguous. Each step has a tab, a title, a narration, a focus, a camera preset, up to two callouts, and optionally a reveal, accents, `params`, `at` and a tryOut. `step.params` must not name a variant key.
- `claims`, `coverage`, `sources`, `illustrative`, `allow`.
- One tryOut, usually on the last step: a prompt, a `check(sim, params, variant)`, a success text and one or more `reachable` parameter sets.

## Slots and units

Narration, titles, callouts, telemetry and success text use slots: `{sim.frames}`, `{sim.frames:bare}`, `{sim.frames:words}`, `{sim.frames:about}`, `{sim.frames:atleast}`, `{sim.frames:atmost}`. The unit prints from the fact unless the slot is bare. A slot naming a missing path fails the build. Rounding is half-up to the fact's precision. Use slots for every computed number; a literal needs an `allow` entry or a source value.

## Voice markers and the lexicon

`[phrase|partId]` in a narration lights `partId` while the phrase is spoken. The markers are stripped from the captions. `lexicon.json` maps a term to its spoken form (whole-word, case-insensitive, longest first); the spoken text is what Kokoro says and what the clip's text hash covers.

## The scenes (`scenes.ts`)

The default export maps each declared mode to a scene module. Each scene file implements the controller in `references/director.md` with the kit's primitives in `references/engines.md`, registers the callout anchors for the ids the story names, and lists its `PRIMITIVES`. Keep a scene compact: assemble parts, register anchors, drive motion from the sim, call `removeMissing` in dynamic 2D scenes.

## Pitfalls

- A number in words counts: "fifty" is audited. Prefer slots.
- A claim must be the sentence the reader sees, word for word, after slot expansion.
- A deferred core topic needs a reason the about text names.
- An equation written with `x` as a letter is not read as multiplication; use `x` with spaces or the multiplication sign.
- A challenge check that is true at the defaults fails the audit.
- The mode toggle appears only for a dual-mode story; a single-mode page must not show it.
- The check records console errors; a vendored warning is noise, an error is a failure.
