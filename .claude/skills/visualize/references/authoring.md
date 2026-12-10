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

Every fact carries a unit from the `Unit` union and may carry a `precision`. `t` is the elapsed seconds for a cyclic subject; a static subject ignores it. Write `model.test.ts` against a separately written reference and the relations the story will claim: direction, monotonicity, edge cases, no NaN, and the challenge's reachability.

`Unit` is a closed union in `kit/model/types.ts`: `%`, `:1`, `x`, `mm`, `m`, `m/s`, `°C`, `s`, `ms`, `Hz`, `kHz`, `frames`, `frames/s`, `calls`, `tokens`, `bytes`, `bits`, `samples`, `count`. Adding one touches `kit/model/types.ts` for the union and `kit/model/units.ts` for `UNIT_SYMBOL`, `UNIT_WORD` and `UNIT_WORD_ONE` (the records make the compiler demand the first two). The audit's two scanners are built from `UNIT_FORMS`, which derives from those three, so a printed number and an equation read the new unit without a scanner edit; a written form the formatter never prints (a British spelling) is added beside that derivation. When equations should convert or combine the unit, add its base scale to `UNIT_SCALES` so a sum can convert it, and its dimension exponents and base to `UNIT_SHAPES` in `audit/arithmetic.ts` so a product carries it.

## The story (`explanation.ts`)

The default export is `{ simModel, story }`. The story's fields, as `kit/model/types.ts` declares them:

- `title`, `about`, `sceneId`, `modes` (`["2d"]`, `["3d"]` or both).
- `variants`: `{ name, label, defaults }[]`; `defaults` holds the variant-controlled keys.
- `controls`: `{ id, label, min, max, step?, unit? }[]`, the sliders in the tune drawer.
- `telemetry`: `{ id, label, format(sim, params, variant) }[]`, the quiet readouts.
- `steps`: numbered from 1 and contiguous. Each step is `{ step, tab, title, narration, focus, accents?, reveal?, camera, params?, at?, callouts, tryOut? }`: `tab` is a string or null, `focus` is a string array or null, `camera` is `{ preset, zoom? }`, `callouts` is `{ target, label, place? }[]` with `place` one of `top`, `bottom`, `left`, `right`, and `tryOut` is `{ prompt, check(sim, params, variant), success, reachable }`. `tab` is the step pill's label and falls back to `title`; `focus` is the ids that stay crisp while the rest recede; `accents` maps a focused id to one of the five accent names (`orange`, `cobalt`, `ember`, `teal`, `gold`) and is validated; `reveal` is the ids the step shows, and a part not in it is hidden. `step.params` must not name a variant key.
- `claims`: `{ text, step, test(sim, params, variant) }[]`.
- `coverage`: `{ source, topics: { topic, core?, where, why? }[] }`. `where` is `step:N`, `challenge` or `deferred`; `core` defaults to true.
- `sources`: `{ id, label, url?, retrieved?, quote?, value? }[]`. `id` is required and unique; `label` is required; `value` is a fact `{ value, unit, precision? }`, and a printed number is backed by matching that value, not by naming the source's id.
- `illustrative`: a string array of phrases; a phrase backs a printed number only when the phrase appears in the same text (case is ignored) and its own whole quantity is the printed one: the same value and the same unit. Digits inside a larger number do not count, so "about 120 ms" does not back 20 ms and "1000 tokens" does not back 0, 10 or 100. The phrase rule is the one way a number with no model, allow or source backing passes.
- `allow`: `{ value, unit, why }[]`, each a literal a page may print, with its reason.

One tryOut, usually on the last step.

A step's `at` is the phase the step opens on, `0` when absent: the elapsed seconds a cyclic subject reads, which a static subject ignores. The build's resolved texts and the audit evaluate `simModel` at `at`; the live page evaluates it at `at` plus the narration playhead, so a step opens on its `at` phase and animates from there. Its `params` merge over the variant's `defaults` for every evaluation of the step, and a key it names may not be a variant key (the story validator refuses one).

## Slots and units

Narration, titles, callouts, telemetry and success text use slots: `{frames}`, `{frames:unit}`, `{frames:bare}`, `{frames:words}`, `{frames:about}`, `{frames:atleast}`, `{frames:atmost}`. `{frames}` and `{frames:unit}` are the same slot: `unit` is the default style. The path is a key of the model's returned record, not a `sim.` prefix; a slot naming a missing path fails the build. The unit prints from the fact unless the slot is `bare`. Rounding is half away from zero to the fact's precision (2.5 prints 3 and -2.5 prints -3). Use slots for every computed number; a literal passes only when it matches a fact at its printed precision, an `allow` entry, a source value, or a declared illustrative phrase.

## Voice markers and the lexicon

`[phrase|partId]` in a narration lights `partId` while the phrase is spoken, and the markers are stripped from the captions. At least one narration must carry a marker: the check fails when no voice-led window is exercised. `partId` must be an id the scene can focus. `lexicon.json` maps a term to its spoken form (whole-word, case-insensitive, longest first); the spoken text (the lexicon pass plus the normalizer) is what Kokoro says and what the clip's text hash covers.

## The scenes

The default export of `scenes.ts` maps each declared mode to a scene module. Each scene file implements the controller in `references/director.md` with the kit's primitives in `references/engines.md`, registers the callout anchors for the ids the story names, and lists its `PRIMITIVES`. `scene-manifest.ts` repeats those primitives as plain data: `{ modes: { [mode]: { primitives: string[] } } }`. The build reads and validates the manifest without loading the drawing engines, so a manifest that disagrees with the scene is not caught; keep the two in step. Keep a scene compact: assemble parts, register anchors, drive motion from the sim, call `removeMissing` in dynamic 2D scenes.

The scene also owns its camera preset table, passed as `cameraPresets` to `createEditorialStage` (2D) or `createStudioStage` (3D). Every `camera.preset` the story names must be a key in each scene's table; a dual-mode story carries one camera per step, so both scenes must define the same names. The story validator cannot see the tables and does not refuse an unknown name: the engine logs a console error and falls back to a default, and the check fails on the console error. The engines' own default presets are listed in `references/engines.md`.

## Deep links

The shell writes `#step=<1-based>&theme=light|dark&variant=<name>&mode=2d|3d` on every state change and reads the same four keys on load and on `hashchange`. See `references/director.md`.

## Pitfalls

- A number in words counts: "fifty" is audited. Prefer slots.
- A claim must be the sentence the reader sees, word for word, after slot expansion.
- A deferred topic needs a `why`; a deferred core topic must also be named in the about text. The about text names the topic, not its reason.
- An illustrative entry is a phrase the text must carry (case is ignored), and the phrase's whole quantity must be the printed one; a phrase that never appears, or whose quantity differs in value or unit, backs nothing.
- An equation written with `x` as a letter is not read as multiplication; use `x` with spaces or the multiplication sign.
- A challenge check that is true at the defaults fails the audit.
- The mode toggle appears only for a dual-mode story; a single-mode page must not show it.
- The check records console errors; a vendored warning is noise, an error is a failure.
