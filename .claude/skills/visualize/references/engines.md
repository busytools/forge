# The drawing kit

Two renderers, one contract. The 2D kit is the tactile studio; the 3D kit is the stage with machine parts and six general parts. Both use the same color lock.

## The 2D kit (`kit/engine-c`)

`createEditorialStage(canvas, { width, height, grid, theme, cameraPresets, initialCamera })` returns a stage:

- `stage.strip(id, { x, y, eyebrow, items })`: a switchboard strip of keycaps; an active key depresses.
- `stage.track(id, { x, y, eyebrow, slots, tiles, evictedTiles })`: a milled rail with numbered slots and spring reorder and eviction.
- `stage.arcLink(id, { from, to, active, accent })`: a thin Bezier thread; the active one pulses.
- `stage.stageNode(id, { x, y, value, sublabel, state, accent, shape })`: a ceramic tile or dial.
- `stage.flowPipe(id, { from, to, rate, active, accent, label, laneOffset })`: a conduit with moving packets.
- `stage.removeMissing(activeIds)`: remove anything not in the set. Call it every update.
- `stage.setFocus`, `setReveal`, `setCamera(preset, zoom?)`, `resetCamera`, `settle()`, `setTheme`, `resize`, `render(dt)`, `getDrawnCount()`, `destroy()`. `settle()` lands the camera springs and every eased entity in one frame, which the shell uses to place a step change under reduced motion.
- `stage.projectAnchor(id)`: the entity's anchor in CSS pixels as `{ x, y, scale, visible }`; an unknown or hidden entity comes back not visible at an off-canvas point, never as an exception. The controller's `getCalloutPos(id)` forwards to it, and a dynamic scene may also read it to decide whether a connector's target is on screen.

Use strips for sequences, tracks for queues and recency, arcs for links, nodes for endpoints and states, pipes for messages.

## The 3D kit (`kit/engine-a`)

`createStudioStage(canvas, { theme, frustumSize, cameraPresets, initialCamera, pixelRatioCap })` returns a stage with museum lighting and an orbit camera:

- `registerPart(id, object, { anchor, accent })`: add a part and, optionally, the local anchor a callout tethers to.
- `projectAnchor(id)`: the registered anchor in CSS pixels as `{ x, y, visible }`, or null for an unknown id.
- `setFocus`, `setReveal`, `goToCamera`, `resetCamera`, `settle()`, `setCameraPreset`, `setTheme`, `render`, `resize`, `getDrawnCount()`.

Machine parts: `cutawayCylinder`, `bladeRing`, `combustorRing`, `shaft`, `pipe`, `spring`, `gear`, `glassVessel`, `liquidVolume`, `gasVolume`, `boxPlate`, `pistonPlunger`, `mistCone`, `baseMount`, `airVolume`, `jetPlume`, `flowRibbon`. Use them for physical subjects: a microphone capsule, a vessel, a machine.

## The drawn count

Each stage counts what its last render pass actually drew, and a scene forwards that count through its controller's required `drawn()`:

```ts
drawn() { return stage.getDrawnCount(); }
```

- `engine-c` (2D) counts every entity across the stage's families (zones, nodes, array rows, connectors, packets, strips, tracks, arc links, stage nodes and flow pipes) whose group is not `display: none`. The canvas mat and dot grid are backdrop and never count.
- `engine-a` (3D) counts every registered part whose reveal alpha is above the 0.01 visibility cut in the last render pass. The room, the shadow floor and the ring are backdrop and never count.

A scene that draws content outside these counters still reports what it drew, and one that genuinely cannot count reports null. The check fails a reported zero by name and names a missing report distinctly, so neither can pass for a drawing.

## The six general parts (`kit/spatial`)

Each part takes one options object and returns a `SpatialPart`: `{ object, anchor, label, update? }`. The `anchor` is a local point on the part, measured before the part's own `position` applies, that a callout can tether to.

- `nodeBlock({ label, position?, size?, tone?, theme? })`: a labeled plate with contour edges and a billboard label. `size` defaults to `[2.4, 0.7, 1.4]` and `tone` to `clayLight`. Anchor: the centre of the top face.
- `link({ from, to, label?, radius?, tone?, packets?, flow?, flowColor?, theme? })`: a clay tube between two `[number, number, number]` anchors, with `packets` riding it. `flow: true` draws the vendored flow ribbon instead, for an invisible force (air, liquid, heat, signal); `flowColor` colors the ribbon and the packets. `from` and `to` must differ. Anchor: the midpoint, raised onto the surface.
- `region({ label, position?, size?, theme? })`: a translucent container with contour edges and an eyebrow label. `size` defaults to `[3.0, 1.8, 1.6]`. Anchor: the centre of the top face.
- `lane({ label, position?, slots?, length?, width?, height?, theme? })`: an ordered channel with numbered slot plates. `slots` defaults to 4, `length` to 3.8, `width` to 1.2 and `height` to 0.28. Anchor: the centre of the first slot's top face.
- `stack({ label, position?, count?, size?, theme? })`: an ordered pile of plates; the label carries the count. `count` defaults to 3 and `size` to `[1.8, 0.22, 1.2]`. Anchor: the centre of the top plate's top face.
- `billboard({ text, position?, height?, theme? })`: a camera-facing label on its own; `height` is the chip's world height. Anchor: the bottom centre of the chip.

These are how an abstract subject (a protocol, an architecture) becomes 3D.

## The callout anchor path

Register each part on the engine-a stage with `registerSpatialPart(stage, id, part, { accent? })`. It stamps `id` on the part for the color-lock walker and calls `stage.registerPart(id, part.object, { anchor: [x, y, z], accent })`, passing the part's anchor through. A scene's `getCalloutPos(id)` forwards to `stage.projectAnchor(id)`, which projects the registered anchor through the part object's world matrix into CSS pixels, so a callout tracks a moving part. A callout whose target was never registered, or whose anchor is off screen, hides rather than drawing at a wrong place.

## The color lock

Structural geometry uses only the four monochrome tones (`clayLight`, `clayMid`, `clayDark`, `graphite`). The five accents (`orange`, `cobalt`, `ember`, `teal`, `gold`) are reserved for focused parts and invisible forces (air, liquid, heat, signal, packets). A structural mesh carrying an accent is a palette violation; the gallery check plants one and requires it to fail.

## Focus, reveal, camera

One thing is lit per step. In 3D the rest dims its colour toward a dim tint and drops its edge opacity; in 2D the rest drops to a dim opacity. Reveal builds or peels the assembly in both, and it is opacity-driven too. A camera preset per step frames the part the step is about; the 2D camera only zooms and pans.

## Camera presets

Both stage factories merge a `cameraPresets` table over their own defaults. The 3D defaults are `hero`, `iso`, `side`, `front`, `intake`, `rear`, `exhaust`, `top` and `closeup`; the 2D defaults are `hero` and `overview`, both framed on the stage centre at zoom 1. A step's `camera.preset` must be a key in the table the scene passes, because the table is the scene's: a dual-mode story must define the same names in both. The story validator cannot see the tables; an unknown name logs a console error from the engine and falls back to a default, and the check fails on the console error.
