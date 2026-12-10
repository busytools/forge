# The director shell

The shell wraps every page: one shared set of chrome around the stage, driven by the story and the scene. `kit/director/dom.ts` builds it into `#app`; `app/app.ts` mounts it; `kit/director/state.ts` is the pure reducer.

## The scene contract

A scene module exports `mount(canvas, ctx)` and `PRIMITIVES`. `ctx` is `{ mode, theme }`. The controller it returns:

- `setFocus(ids, accents)`: the focused parts stay crisp; the rest recede.
- `setReveal(ids)`: which parts are shown.
- `setCamera(preset, zoom)`, `resetCamera()`.
- `setTheme(theme)`, `resize()`.
- `getCalloutPos(id)`: `{ x, y, visible }` in CSS pixels, or null.
- `update(dt, sim, params, step)`: called every frame.
- `dispose()`.

`PRIMITIVES` names the primitives the scene uses; the story validation and the check read it.

## The control surface

`window.__studio` is how the headless check drives the page:

- `state()`: sceneId, step (0-based index), stepTitle, variant, theme, mode, modes, playing, soundOn, captionsOpen, controlsOpen, playhead, duration, params, sim, texts, telemetry, callouts, challenge, focus, voicePart.
- `seekStep(k)`, `seekTime(seconds)`, `setPlaying(on)`, `setVariant(name)`, `setTheme(t)`, `setMode(m)`, `setSim(patch)`.
- `diagnostics()`: primitives, modes, variants, steps, challenges, compileErrors, runtimeIssues.

## Modes

A lesson declares `modes`. The shell shows a toggle only when there are two. A mode switch keeps the step, variant, theme and playhead: the shell disposes the current controller, replaces the canvas (a WebGL context cannot become a 2D one) and mounts the other scene.

## Chrome

Top bar: title, about, step pills, telemetry, mode toggle, theme, sound, captions. Subtitle bar with progress. Dock: previous, play, next, variants, tune, reset. Callouts are capped at two per step, separated by at least 8px and clear of the chrome by 8px. The challenge card is visible at its step and pauses on arrival.

Keyboard: left and right steps, space plays, T opens the tune drawer, D switches the theme, M mutes, C toggles captions, R resets the camera. Deep links: `#step`, `#theme`, `#variant`, `#mode`.

Reduced motion: under `prefers-reduced-motion: reduce` the clock and the model's `t` freeze, so the page is still.

Touch: every control takes a 44px target under `pointer: coarse`. The page is checked at 430 wide with touch emulation.

## Voice-led focus

`[phrase|partId]` in a narration marks a phrase that lights a part. The markers are stripped from the captions and the DOM text; the phrase's character share of the narration becomes a `voiceLink` window, and the shell focuses `partId` while the playhead is inside the window. `seekTime` is how the check exercises it.
