# The look

The page inherits the vendored studio kit's design system. The tokens live in `kit/director/chrome.css` and the engines; change them there, not in an example.

## Color lock

Structure uses four monochrome tones:

| Token | Hex | Use |
|---|---|---|
| clayLight | `#f1f0ea` | outer housings, primary plates, ceramic cards |
| clayMid | `#d6d4cc` | secondary casings, inner baffles |
| clayDark | `#9b9991` | dense frames, collars |
| graphite | `#4b4e54` | shafts, fasteners, dark hardware |

The accents are reserved for focus and invisible forces:

| Token | Hex | Use |
|---|---|---|
| orange | `#e05a1e` | mechanical drive, energy, the primary highlight |
| cobalt | `#2563eb` | cool air and fluid, reads, stable streams |
| ember | `#ef4444` | heat, pressure, eviction |
| teal | `#0d9488` | verified state, clean flow, mist |
| gold | `#d69624` | compression, torque, key transitions |

A structural mesh carrying an accent is a defect; the palette check proves it fails.

## Themes

Light sits on warm gallery paper `#f6f5f0`; dark sits on obsidian `#111317` with luminous matte-clay solids and matte-ivory tiles. Dark is not an inversion: keep the same top-to-side step and the same accents. The stage background is one soft radial gradient per theme, set by `--canvas-bg` in `chrome.css` and by engine-c's own mat; a page adds no background of its own.

## Type

One sans family (Studio Sans, Manrope) for UI and labels; one mono (Studio Mono, IBM Plex Mono) for numbers and readouts. Sentence case, plain verbs, one name per action. Titles are short; aim for one action in a dozen words or fewer.

## Emphasis

One thing is lit per step. In 3D the rest dims its colour toward a dim tint and drops its edge opacity; in 2D the rest drops to a dim opacity. Reveal builds and peels the assembly in both. The cause must be visible at rest: a step's change leaves a visible trace. Callouts are quiet chips with a hairline leader to their part; at most two.

## Chrome

The stage is full-bleed and quiet; the top bar, subtitle bar and dock are translucent and thin. Only Play is filled. Controls are quiet until used. The page should read as one instrument, not a dashboard.

## What the checks cannot judge

Whether the representation teaches, whether the composition is beautiful, and whether the steps flow. Look at the step screenshots and the mode switch, and compare against the two examples.
