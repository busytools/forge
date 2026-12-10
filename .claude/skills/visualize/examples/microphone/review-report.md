# Microphone page review

Verdict: pass. The lifted narrow frames camera puts the whole step 6 pile, its frame-count label and its callout clear of the clamped caption card at 430, and every earlier confirmation still holds.

Artifact: de2149cb18be00fd0245ff5eb9f2de00c0ffb6032734976fe4d99753ae8ef8eb

The five record hashes were recomputed from the files and all match: model 3df12c7145050b999554a1edc0338a2c32a936ecc3add5d9d5c8c3b2e811fd53, story ffa7bfc3a2abfd256e6fd30255c754111d12596d261780439df846f13b039103, rendered 6684e9c79d535e5fb31d290bf835256963cad373906013be6f0ef819a6acddca, artifact de2149cb18be00fd0245ff5eb9f2de00c0ffb6032734976fe4d99753ae8ef8eb, evidence e40ca34fc11c56aed37dd401bdb2d4bd6249e2f3b60e76d3e0e3968ae3953401. A fresh build reproduced the artifact hash byte for byte, all 56 evidence cells match their shot files on disk, and the evidence's own checks pass: no console error, no external request, no CSP violation, 0 axe violations, and the keyboard, reduced motion, mode switch, voice-led, DOM text, telemetry, challenge, touch and callout checks all green.

## What I checked

The model, story, lexicon and scene; all 56 evidence cells; the four step 6 cells and the step 1 and step 7 cells pixel by pixel; a fresh live drive of the built page at 430x900 with touch at both themes and both variants, stepping to steps 1, 6 and 7 with 500 ms settles and repeating step 6 at the check's own 120 ms settle, with captions-off captures of the same states to see the scene's full extent; the caption DOM and scroll behaviour; the Tune panel and slider hit tests at 430 and 1600; the diagnostics; the model's tests (6 of 6 pass); and both sources, fetched on 2026-12-10.

## The narrow-camera fix

1. Step 6 at 430, pass. The narrow frames camera is now position [2.9, 1.75, 10.6], target [3.0, -0.85], zoom 0.95. In the four delivered cells the pile's fills and edge lines end at y 570 (light word, light sentence) and y 569 to 570 (dark word, dark sentence); a live capture of the same states ends at 570 at the check's 120 ms settle and 571 settled. The caption card's top edge is y 586 in every cell, so the stack clears it by 15 to 16 px, well above the 8 px bar. The "25 frames" and "100 frames" label pill occupies y about 380 to 441 (about 145 px clear), and the "the PCM frames" callout box is y 434 to 463 (123 px clear), all in light and dark, word and sentence. The label and the callout meet at a shared corner without covering each other. My live drive re-themes and re-steps the same states and reproduces the same geometry.

## The earlier confirmations

- Frame count: pass. The label reads "25 frames" in word and "100 frames" in sentence; the sim reports 25 and 100 frames and the telemetry reads FRAMES 25 frames and 100 frames, with 8000 samples and 16000 bytes at 0.5 s and 32000 and 64000 at 2 s.
- 430 step 1 framing: pass. The capsule (about x 210 to 390, y 355 to 525) and the whole blue wave (about x 30 to 205, y 355 to 525) are in frame, in light and dark, word and sentence, and above the card top at 586.
- 430 step 7: pass. In the four delivered cells the pile's fills run y 487 to 576, the count label about 460 to 482, the "the text" billboard about 330 to 355, and the challenge card 214 to 307. The card top is 586, so the pile clears it by 10 px and everything else by more.
- Caption: pass. At every measured 430 state the card is at y 586 with max-height 128 px and overflow-y auto, its clientHeight is 126 while its scrollHeight is 245 at step 6, its align-items is flex-start, and the text span's clientHeight equals its scrollHeight (223 px) with clientWidth equal to scrollWidth (177 px), so the whole narration is present and unclipped in the DOM. At scrollTop 0 the first line sits at y 597, at the top of the card; scrolling reaches 119.5 and returns to 0, the card carries tabindex 0, and its bottom is 8 px above the dock top at 722.
- Tune: pass. At 430 the panel is y 648 to 714, 8 px above the dock top at 722, the caption lifts to 512 to 640 above it, the range input is x 179.8 to 291.8, y 659 to 703, and elementsFromPoint at its centre returns the input first. At 1600 the panel is y 888 to 926 above the dock top at 934 and its input is the top hit. A drag moved the value in the previous round and the control is unchanged.
- The chain and the claims: pass. The narration walks air pressure, the diaphragm, the coil in a magnetic field, the voltage, the ADC, the frames and the model. The three claims appear word for word in their steps ("16 kHz sampling captures sound up to 8 kHz", "Each sample takes two bytes", "At 20 milliseconds a frame, one second is fifty frames"), and the model's six tests hold them for both variants.
- The sources: pass. The PCM page carries the quoted definition and describes sampling at uniform intervals, quantization to digital steps, and a bit depth setting the number of levels; the Nyquist page carries "0.5 cycles/sample", which is 8000 Hz at 16 kHz and is what the 8 kHz claim rests on. Both fetched on 2026-12-10.
- Color lock: pass. Structure stays on the clay and graphite tones; cobalt and teal carry the air and the signal as invisible flows; the registered parts' accents mark only the focused part at its step, the same in dark.
- Single mode: pass. modes is ["3d"], no .sd-modes element is drawn, and the mode-switch check passes.
- Dock wrap: pass. At 430 the dock is 215 by 158 px at y 722 to 880, wrapping three rows; Tune is visible at 69.3 by 44 px (y 829 to 873), and every touch control I found is at least 44 px (17 in this drive; the evidence counts 18, all passing).

## Known limitations, not findings

- A billboard chip's theme styling is fixed at the last scene rebuild, so a 430 cell can carry the other theme's chip; it stays legible and the frame-count label itself re-themes correctly.
- With Tune open the caption lifts and can cover scene subjects; the brief holds the tune-open state only to the panel-above-dock and slider-reachability checks.

## Findings

None open. The previous finding, 430-step6-pile-behind-caption, is fixed on this artifact: the pile now ends at y 570 against the card top at 586 in all four step 6 cells, with the label and callout above it.
