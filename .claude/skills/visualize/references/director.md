# The director shell

The shell wraps every page: one shared set of chrome around the stage, driven by the story and the scene. `kit/director/dom.ts` builds it into `#app`; `app/app.ts` mounts it; `kit/director/state.ts` is the pure reducer.

## The scene contract

A scene module exports `mount(canvas, ctx)` and `PRIMITIVES`. `ctx` is `{ mode, theme }`. The controller it returns:

- `setFocus(ids, accents)`: the focused parts stay crisp; the rest recede.
- `setReveal(ids)`: which parts are shown.
- `setCamera(preset, zoom)`, `resetCamera()`.
- `settle()` (optional; `SceneController` declares it as `settle?()`): land the eased camera, reveal and focus targets in one frame. The shell probes for it and calls it after a state change under reduced motion, where the per-frame delta is zero and the springs would otherwise never arrive; a scene that omits it will not place a step change for a reduced-motion reader.
- `appliedTarget()` (optional; `SceneController` declares it as `appliedTarget?()`): `{ reveal, camera }`, what the scene has actually landed. The shell reports it through `state()`, and the check refuses a page that does not expose it, because the step's camera and reveal landing is otherwise asserted by a screenshot the chrome can change by itself.
- `drawn()` (required; `SceneController` declares it as `drawn(): number | null`): how many content primitives the scene drew in its last frame, or null when it genuinely cannot count. The shell reports it through `state()`, and the check fails every cell whose scene reports zero ("the scene drew nothing") or no count at all ("the scene reported no drawn count"), so a page whose backdrop alone carries colours cannot pass for a drawing. `references/engines.md` says what each engine's counter includes and how a scene forwards it.
- `setTheme(theme)`, `resize()`.
- `getCalloutPos(id)`: `{ x, y, visible }` in CSS pixels, or null.
- `update(dt, sim, params, step)`: called every frame.
- `dispose()`.

The root's `scene-manifest.ts` is the Node-safe claim about the scenes: `{ modes: { [mode]: { primitives: string[] } } }`, plain data the build reads and validates against the kit's known primitives without loading the drawing engines. The build refuses a root with no `scene-manifest.ts`. A scene module's own `PRIMITIVES` is the list the mounted page reports in `diagnostics()`.

## The control surface

`window.__studio` is how the headless check drives the page:

- `state()`: sceneId, step (0-based index), stepTitle, variant, theme, mode, modes, playing, soundOn, captionsOpen, controlsOpen, playhead, duration, params, sim, texts, telemetry, callouts, challenge, focus, voicePart, drawn (the count `drawn()` returned, or null when the scene cannot report it), and, when the scene reports them through `appliedTarget()`, the `reveal` and `camera` it has actually landed.
- `seekStep(k)`, `seekTime(seconds)`, `setPlaying(on)`, `setVariant(name)`, `setTheme(t)`, `setMode(m)`, `setSim(patch)`.
- `diagnostics()`: primitives, modes, variants, steps, challenges, compileErrors, runtimeIssues.

## Modes

A lesson declares `modes`. The shell shows a toggle only when there are two. A mode switch keeps the step, variant, theme and playhead: the shell disposes the current controller, replaces the canvas (a WebGL context cannot become a 2D one) and mounts the other scene.

## Chrome

Top bar: title, about, step pills, telemetry, mode toggle, theme, sound, captions. Subtitle bar with progress. Dock: previous, play, next, variants, tune, reset. Callouts are capped at two per step, separated by at least 8px and clear of the chrome by 8px. The challenge card is visible at its step and pauses on arrival.

Keyboard: left and right steps, space plays, T opens the tune drawer, D switches the theme, M mutes, C toggles captions, R resets the camera. The shell rewrites the hash on every state change as `#step=<1-based>&theme=light|dark&variant=<name>&mode=2d|3d`, and it reads those four keys back on load and on `hashchange`, so a deep link opens the page at that step, theme, variant and mode.

Reduced motion: under `prefers-reduced-motion: reduce` the shell hands the scene a zero delta every frame, so the drawing stays still, and a step change lands its camera and reveal in one settle pass rather than a glide. The transport keeps running: the narration plays, the steps advance, and the progress strip stays visible and advances with the clock.

Touch: every control takes a 44px target under `pointer: coarse`. The page is checked at 430 wide with touch emulation.

## Voice-led focus

`[phrase|partId]` in a narration marks a phrase that lights a part. The markers are stripped from the captions and the DOM text; the phrase's character share of the narration becomes a `voiceLink` window, and the shell focuses `partId` while the playhead is inside the window. `seekTime` is how the check exercises it.
