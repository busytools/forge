# The drawing kit

Two renderers, one contract. The 2D kit is the tactile studio; the 3D kit is the stage with machine parts and six general parts. Both use the same color lock.

## The 2D kit (`kit/engine-c`)

`createEditorialStage(canvas, { width, height, theme })` returns a stage:

- `stage.strip(id, { x, y, eyebrow, items })`: a switchboard strip of keycaps; an active key depresses.
- `stage.track(id, { x, y, eyebrow, slots, tiles, evictedTiles })`: a milled rail with numbered slots and spring reorder and eviction.
- `stage.arcLink(id, { from, to, active, accent })`: a thin Bezier thread; the active one pulses.
- `stage.stageNode(id, { x, y, value, sublabel, state, accent, shape })`: a ceramic tile or dial.
- `stage.flowPipe(id, { from, to, rate, active, accent, label, laneOffset })`: a conduit with moving packets.
- `stage.removeMissing(activeIds)`: remove anything not in the set. Call it every update.
- `stage.setFocus`, `setReveal`, `setTheme`, `render(dt)`.

Use strips for sequences, tracks for queues and recency, arcs for links, nodes for endpoints and states, pipes for messages.

## The 3D kit (`kit/engine-a`)

`createStudioStage(canvas, { theme, frustumSize, cameraPresets })` returns a stage with museum lighting, an orbit camera, `registerPart(id, object, { anchor, accent })`, `setFocus`, `setReveal`, `goToCamera`, `resetCamera`, `setTheme`, `render`, `resize`.

Machine parts: `cutawayCylinder`, `bladeRing`, `combustorRing`, `shaft`, `pipe`, `spring`, `gear`, `glassVessel`, `liquidVolume`, `gasVolume`, `boxPlate`, `pistonPlunger`, `mistCone`, `baseMount`, `airVolume`, `jetPlume`, `flowRibbon`. Use them for physical subjects: a microphone capsule, a vessel, a machine.

## The six general parts (`kit/spatial`)

- `nodeBlock({ id, label, at, size, tone })`: a labeled block with edges and a billboard.
- `link({ from, to, tone, flow })`: a tube or ribbon between anchors, with packets when `flow`; invisible forces use `flowRibbon`.
- `region({ at, size, label })`: a translucent container with an eyebrow.
- `lane({ at, slots, label })`: an ordered channel with recessed slots.
- `stack({ at, count, label })`: an ordered pile with a count.
- `billboard({ text, at, size })`: a camera-facing label.

These are how an abstract subject (a protocol, an architecture) becomes 3D.

## The color lock

Structural geometry uses only the four monochrome tones (`clayLight`, `clayMid`, `clayDark`, `graphite`). The five accents (`orange`, `cobalt`, `ember`, `teal`, `gold`) are reserved for focused parts and invisible forces (air, liquid, heat, signal, packets). A structural mesh carrying an accent is a palette violation; the gallery check plants one and requires it to fail.

## Focus, reveal, camera

One thing is lit per step; everything else recedes by tone, never by transparency. Reveal builds or peels the assembly. A camera preset per step frames the part the step is about; the 2D camera only zooms and pans.
