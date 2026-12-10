# Review: forge-architecture

Artifact: 8682fd48efc0b45e6df68fd215c5eb359e8d114747bb61223a6d2b007735c02e
Verdict: pass. No open findings.

## Hashes recomputed

- model.ts: c6ffdd27d3bf2d11f28035c8b6a9f95486476a99080f805e72739182dde4f9e9
- explanation.ts: 88b9fb1bf93527a7df2b23875aa93d18d44e620f6417d41d0da9ceb7a23e9db0
- dist/forge-architecture.rendered.json: e8e6a095712a379c3ebee2f0addcdae03d1f4ca29428ab03ccaae4677abbbee7
- dist/forge-architecture.html: 8682fd48efc0b45e6df68fd215c5eb359e8d114747bb61223a6d2b007735c02e, the artifact the brief names.
- evidence.json: 9bc664658b665316bd9dda45c463ff704426a1b96676c72fd09ca93d036a0f99. This is the recaptured file; commit 389564780 changed only the shot and state hashes from the previous blob a06737f0, so the evidence still attests the same page.
- shots: all 112 cells the evidence names hash to their cell's shotSha256, and no file the evidence names is missing. The record's shots array is those 112 pairs. The evidence's own artifactSha256 equals the built page.

## What I read as a person

I read 64 of the 112 cells, covering every width, theme, variant, mode and step:

- 1600-light-quick-2d steps 1 to 7.
- 1600-dark-quick-2d steps 1, 4, 6, 7.
- 1600-light-tool-heavy-2d steps 1, 4, 6.
- 1600-dark-tool-heavy-2d steps 1 to 7.
- 430-light-quick-2d steps 1, 4, 6.
- 430-dark-quick-2d steps 1, 4, 6, 7.
- 430-light-tool-heavy-2d steps 1 to 7.
- 430-dark-tool-heavy-2d steps 1, 5, 6.
- 1600-light-quick-3d steps 1, 4, 6, 7.
- 1600-dark-quick-3d steps 1, 4, 6, 7.
- 1600-light-tool-heavy-3d steps 1, 4, 5, 6.
- 1600-dark-tool-heavy-3d steps 1, 6.
- 430-light-quick-3d steps 1, 4, 6, 7.
- 430-dark-quick-3d steps 1, 6.
- 430-light-tool-heavy-3d steps 1, 4, 5, 6.
- 430-dark-tool-heavy-3d steps 1, 6.

In 2D the drawing reads as intended at both widths and both themes. The station row (composer, session, engine, tools, transcript) is legible, with tools present only when the turn calls one. The frame strip counts 3 tiles in quick and 12 in tool-heavy; the call sequence and the tool result arc appear only in tool-heavy. The accents follow the narration: composer blue at steps 1 and 2, session and engine teal at step 3, engine and tools teal with the first assistant tile and first tool_use tile at step 4, the first tool_result tile and C1 orange with the return arc at step 5, the fin tile teal and the end tile orange at step 6, and the transcript orange at step 7. Every callout sits on its anchor and names the right thing: the question, the socket, the session task, the engine and the tool call, the tool result, the result frame, the transcript.

In 3D the client, server and view bands, the six blocks, the result plate and the transcript are legible in both themes. The tools block, the tool call callout and the tool result callout exist only in tool-heavy, and the drawn count agrees (12 in quick, 13 in tool-heavy, from the evidence). The result plate turns peach with the result frame callout at step 6, and the transcript block turns peach with the transcript callout at step 7. The frame stream link carries its label and packets, and the frames and tool calls billboards carry the model's numbers.

At 430 the header stacks without overlap: title, the telemetry pill on two lines, the mode group, icon-only theme, sound and caption buttons with accessible names, then the seven step tabs. The dock wraps and the caption card clamps long narrations with a More mark. The narrow zoom crops the scene to the focused row, which is the intended focus framing; focused blocks and their callouts stay visible at every step I read.

## What I drove live

I opened the built page in the browser at 430 by 900 on the tool-heavy variant.

- Steps 1 to 7 switched by tab, and the 2D and 3D groups and the light and dark theme both drew as recorded. The browser console recorded no errors and no warnings.
- Tune opened a Tool calls slider at 3. Moving it to 5 changed the telemetry to 5 calls, 10 tool frames, 6 round trips and 18 frames.
- The tool-heavy default at step 7 is unsolved, because 12 frames is not past the target of 12. With the slider at 5 the challenge card turns Verified and reads "You reached 18 frames." with a Finish button.
- In this machine's CEF render at 430 the step 4 caption fits without clamping and draws in full. The recorded 430 cells show the clamped state with the More mark; the clamp depends on the capture engine's font metrics. The evidence's keyboard check passed on the clamped state.

## The model and its sources

The model is right. One turn is a prompt, an init frame counted apart, one assistant frame per round trip, two tool frames per tool call and one result, so frames equal 3 + 3 times the calls. All six tests in model.test.ts pass on this machine: the 0 to 5 call range, both variant defaults, the printed equation, every story claim against every variant, and the challenge starting unsolved and being solved by its reachable set.

The source labels check out against the files they name.

- crates/forge-test-harness/baselines/sdk/2.1.280/bash_tool.jsonl is 14 lines. Apart from the init and the system hook lines, the conversational frames are 1 prompt, 3 assistant frames (text, tool_use, text), 1 tool_result as an inbound user frame and 1 result, which is 6. The model prints 6 for one call.
- crates/forge-test-harness/baselines/sdk/2.1.280/backgrounded_bash_lifecycle.jsonl is 27 lines. Apart from the init and the background-task and thinking-token system lines, the conversational frames are 1 prompt, 7 assistant frames (three carry tool_use, three carry thinking, one final text), 3 tool_result user frames and 1 result, which is 12. The model prints 12 for three calls.
- docs/book/src/architecture.md and docs/book/src/wire-contract.md support the rest: forge spawns an engine per session and speaks stream-json to it over stdio, never re-implements the agent loop, keeps per-session actors in forge-workspace, and names the transcript fold in forge-server. crates/forge-sdk/src/transport/codec.rs decodes the "user" frames, so the step 5 sentence that the SDK decodes the inbound tool_result frame holds.
- The story teaches all eight coverage topics at the steps it claims: composer and socket at step 2, session task and engine at step 3, tool call at step 4, tool result at step 5, result frame at step 6, transcript at step 7.

The step 7 sentence attributes the frame fold to the session task, while the book's crate table names the transcript fold in forge-server and separately names the session task's own fold. I read the sentence as the process-level simplification the page is, not a false statement about the wire, because the session task is the server process's actor that consumes the frames.

## Claims word for word

- "each tool call adds two tool frames and one model round trip" appears in step 4's narration as "each tool call adds two tool frames and one model round trip inside the engine", and step 4 renders the matching counts.
- "the turn ends on the result frame" appears in step 6's narration word for word, and step 6 highlights the end tile and the result frame callout.
- "the frame total is the prompt, the assistant frames, the tool frames and the result" appears at the start of step 6's second sentence, with only the sentence's capital T differing, followed by the arithmetic that sums to the printed total.

## Findings

None.

## Known limitations, not findings

- The voice model files cannot be re-hashed from this machine. ~/Library/Caches/forge-tts holds a 4-byte placeholder named model_quantized.onnx, and the config and tokenizer files are absent. The voice block in review.json is copied from voice.json as the gate requires; its model file hashes were not verified against bytes on disk here.
- The shots folder holds 11 PNGs the evidence does not name: 1600-step1-2d.png, 1600-step1-3d.png, 1600-step4-2d.png, 1600-step4-3d.png, 1600-step4-toolheavy-2d.png, 1600-step7-challenge-2d.png, 1600-step7-challenge-verified-2d.png, 430-step1-2d.png, 430-step1-3d.png, 430-step4-2d.png and 430-step4-3d.png. I opened 1600-step7-challenge-2d.png: it shows an earlier page version (07 Board, target 11), so it is not this artifact. They are outside the record and were left in place because this pass writes only the two record files.
- There were no external URL sources to fetch. The story's sources are repository paths, which I read directly. No loopback, private, link-local or file URL source was refused.
- I did not rebuild the page for a byte-for-byte reproduction check, because this pass is confined to the record files and must not touch dist. The evidence's artifact hash and the current artifact agree, and every hash above is the current file's own.
- At 1600 in tool-heavy the composer camera at steps 1 and 2 pushes the frame strip and call track partly past the right edge, and the tools camera at step 5 cuts the strip's left tiles. The active station and its callout stay in frame, and steps 4, 6 and 7 frame the strip whole, so I read this as the intended focus camera rather than clipping.
- At 430 the focus camera crops the scene to the focused row, and the challenge card overlays the top of the scene; in 3D at step 7 it covers the client band. The focused block and callout stay visible.
- Tune recomputes the live telemetry and the challenge, while the caption keeps the variant's resolved numbers, and moving to another step resets the inputs to the variant defaults. This is the director's design: a param change re-derives telemetry and the challenge but not the resolved story text.
