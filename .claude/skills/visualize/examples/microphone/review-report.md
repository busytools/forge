# Microphone page review

Verdict: pass. The previous verifier's open defect is fixed on this artifact: in all four 430 step 7 cells the challenge card now clears the "the text" billboard, and the chip and every glyph are fully visible with about 21 px of clear space below the card. All five record hashes match the files they name, all 56 shots hash to their evidence cells, the model and its tests hold, the three claims appear word for word in their steps in both variants, and both cited sources are public and were fetched.

Artifact: e17a31d6da2c5f9221f6ce89052429f197719f658e1c2e34cd9cd29fc48c87ec

## Hashes recomputed from the files they name

- model.ts: 5d4b88e319c5daaa7a1d348c73b480cb0aa6069fb3ba270355bcc26bed263ae3
- explanation.ts: a869d61c18a54ca462615feb45b0175d02bd390b2e49b01199c85cbaf85f9949
- dist/microphone.rendered.json: 593e6fbd5892cf6094b27b91fcbb532bce1b119f5b137238405f6d3e1dc7c941
- dist/microphone.html: e17a31d6da2c5f9221f6ce89052429f197719f658e1c2e34cd9cd29fc48c87ec
- evidence.json: 5ce87fcfaf429e88e446c2aabffb6ceb100710ad28316973887ace5cee0f875c
- Every shot: all 56 files under shots/ hash to the shotSha256 of their evidence cell (0 mismatches, 56 unique filenames, none missing), and the evidence's own artifactSha256 equals the built page above. Ten older PNGs sit in shots/ that no cell names; they are not part of the record and I did not use them.

## The fix from the previous record, confirmed

The previous verifier found that at 430 on step 7 the "NOW YOU TRY" challenge card's bottom edge cut across the top of the "the text" billboard chip and the tops of its glyphs in all four 430 step-7 cells. The fix commit ceee8ad8b moved the billboard in `scene.3d.ts` from y 1.7 to y 1.2, so in the portrait text framing the chip projects below the card; the page was rebuilt and the evidence recaptured (HEAD 389564780).

I read all four cells in full: 430-light-word-3d-step7.png, 430-dark-word-3d-step7.png, 430-light-sentence-3d-step7.png and 430-dark-sentence-3d-step7.png. In every one the chip is fully below the card with clear space between them, and the whole label "the text" is drawn with no clipped glyph in either theme or either variant. A pixel decode of the four PNGs puts the card's bottom edge at y 331, the chip's top edge at y 352 and the first glyph rows at y 363 to 373, so there are about 21 px of clear space between the card and the chip and about 32 px before the glyphs. The same fix holds at 1600: the step-7 chip sits at y 397 to 457, well clear of the top-left challenge card, in both themes and both variants.

## The model and its tests

`model.ts` and `model.test.ts` read, and `node --test examples/microphone/model.test.ts` run on this machine on 2026-12-11: 6 of 6 pass. The model is right for the capture it teaches: 16 kHz at 16 bits gives 2 bytes per sample; 20 ms frames give 50 frames a second; samples = 16000 x seconds, bytes = 2 x samples, frames = 50 x seconds; Nyquist is sampleRate / 2, 8000 Hz; the challenge target is 120 frames. The word variant (0.5 s) resolves to 8000 samples, 16000 bytes and 25 frames; the sentence (2 s) to 32000, 64000 and 100, and the rendered telemetry matches both. Each coverage topic appears in its step: the capsule and sound wave at 2, the diaphragm at 3, induction in the coil and magnet at 4, sampling and the Nyquist limit at 5, PCM bytes at 5 and 6, energy frames at 6, and the model and the text at 7.

## The claims, word for word

All three claim texts appear word for word in their step's rendered narration (only sentence-initial capitalization differs): "16 kHz sampling captures sound up to 8 kHz" and "each sample takes two bytes" in step 5, and "at 20 milliseconds a frame, one second is fifty frames" in step 6, in both variants. The step 5 arithmetic as printed is right in both variants (16000 Hz x 0.5 s = 8000 samples, 16000 bytes; 16000 Hz x 2 s = 32000 samples, 64000 bytes), and so is step 6's (25 and 100 frames). The challenge prompt resolves to "Can you push one capture past 120 frames?" on step 7; the defaults (25 and 100 frames) fail it, the control's 4 s maximum reaches 200, and the test proves the reachable set solves it.

## The sources

Fetched on 2026-12-11, both from public `https` addresses: https://en.wikipedia.org/wiki/Pulse-code_modulation and https://en.wikipedia.org/wiki/Nyquist_frequency (en.wikipedia.org resolves to 185.15.59.224 here). The PCM quote appears verbatim on its page: "Pulse-code modulation (PCM) is a method used to digitally represent analog signals." The Nyquist page's definition matches the recorded quote ("the frequency whose cycle-length (or period) is twice the interval between samples", "thus 0.5 cycles/sample"), which is what the 8 kHz claim rests on at a 16 kHz rate. No URL was refused, and none needed fetching from a private or local address.

## What else I checked

The evidence's own checks all pass: 56 cells, no load failure, no console error, no CSP violation, 0 axe violations, and the keyboard, reduced-motion, mode-switch, voice-led, DOM-text, telemetry, challenge, touch and callout checks green. The built page is one file with the CSP meta in place and no external resource: `connect-src` is `'none'`, the only URLs in it are two XML namespace strings and the two source links' hrefs, and its five requests are the page itself, two `data:` fonts and two same-page hash navigations. The rendered sidecar carries 7 steps x 2 variants, with the narration and telemetry I compared above.

## Cells I read

I opened all 56 evidence cells in full (the four 430 step-7 cells also cropped and enlarged at the card/label junction, and the four 430 step-7 PNGs decoded pixel by pixel at the junction):

- 1600 light word, steps 1, 2, 3, 4, 5, 6, 7
- 1600 light sentence, steps 1, 2, 3, 4, 5, 6, 7
- 1600 dark word, steps 1, 2, 3, 4, 5, 6, 7
- 1600 dark sentence, steps 1, 2, 3, 4, 5, 6, 7
- 430 light word, steps 1, 2, 3, 4, 5, 6, 7
- 430 light sentence, steps 1, 2, 3, 4, 5, 6, 7
- 430 dark word, steps 1, 2, 3, 4, 5, 6, 7
- 430 dark sentence, steps 1, 2, 3, 4, 5, 6, 7

The four 430 step-7 cells are 430-light-word-3d-step7.png, 430-dark-word-3d-step7.png, 430-light-sentence-3d-step7.png and 430-dark-sentence-3d-step7.png; each is named again under "The fix from the previous record".

## Findings

1. 430-step7-challenge-over-text-label (fixed): at 430 on step 7 the challenge card's bottom edge cut across the top of the "the text" billboard in both themes and both variants, hiding part of the final step's label. Fixed on this artifact: the billboard moved from y 1.7 to y 1.2 in `scene.3d.ts`, and the four 430 step-7 cells now show the chip and every glyph fully below the card with about 21 px of clear space.

No new defects found.

## Known limitations, not findings

- The caption's "More" pill is the page's own clamp indicator (`.sd-sub-more`, absolute at the bottom-right, `pointer-events: none`, commented as the clamp notice). It overlays a few characters of the last visible caption line at 430 by design; the whole narration is in the DOM and the card is scrollable.
- At 430 the capsule body is cropped by the viewport edge on steps 2 and 3, and at 1600 it is partly off the left edge on steps 5 and 6; the step's subject and its callout stay in frame, so the crop reads as the step's framing rather than a collision.
- No live browser drive and no rebuild were run in this verification: the five hashes are recomputed from the delivered files, the evidence's checks are read from evidence.json, and the shots are the delivered captures. The record attests this machine's delivered artifacts, not a fresh capture.
- The ten unlisted PNGs in shots/ (the older `1600-step*.png` and `430-step*.png` files) are outside the record.
- The `voice` block is copied from voice.json as the record requires; the Kokoro model files are not present on this machine, so their sha256 values were copied rather than recomputed from the files.
