# Review: forge-architecture

Artifact: aadf9e8db91bc43553262bc5e3b566c2bc7932bbaa0b0df61f2b6f03d631c795
Verdict: pass (no open findings)

## The 430 caption clamp, re-checked

The clamped subtitle now top-aligns, and the start of every long narration is on screen at
scrollTop 0. Measured on the fresh build at 430x900 with touch, captions on (the default),
light and dark, both modes, both variants:

- The card bottom is 714 and the dock top is 722 on every step. The card top is 586 wherever
  the narration clamps (588.5 at step 1, where it fits), with clientHeight 126 against
  scrollHeight 135 to 245.
- At scrollTop 0 the first line's box sits at 597.5, which is 11.5px below the card top
  against 10px of padding: the narration opens on its first word. Step 7 begins "The session
  task folds the frames into the conversation record", step 4 "The engine answers with an
  assistant frame", step 3 "The server's session task owns the turn".
- Scrolling to the end (step 7: scrollTop 0 to 58; step 3: 0 to 119) leaves the last line
  13.9 to 14.0px above the card bottom, so the whole narration is reachable. Step 2 scrolls
  18px; step 1 fits. The DOM text equals the rendered narration at every step.

Read in 430-light-tool-heavy-2d-step4.png, 430-light-tool-heavy-2d-step7.png and
430-light-tool-heavy-3d-step7.png, and in their dark copies: every long caption opens on its
first line, and nothing is pulled above the card's scroll origin.

## The earlier findings, re-checked

1. The 430 3D step 7 transcript callout: fixed. Settled, "the transcript" chip is 99.9 by 29
   at x 165, y 494.7, and its anchor projects at (215, 576), 10px above the card top 586. The
   transcript node's label and dot draw above the card in both themes; the leader reaches the
   node, not the dock.

2. The 430 2D call sequence: fixed. Settled at tool-heavy step 4, the CALL SEQUENCE track
   spans y 506.2 to 551.4 and its three tiles 512.2 to 545.4, above the card top 586. C1 is
   teal at step 4 and orange at step 5; all three tiles stay visible at steps 6 and 7, in
   both themes.

3. The tune panel: fixed. Opened at 430x900, the panel is x 82 to 348, y 648 to 714, the
   subtitle lifts to 512 to 640 and the dock top is 722. The slider is 112 by 44 at centre
   (216.8, 681), and elementFromPoint at that centre returns the input itself.

4. The wire account holds against
   crates/forge-test-harness/baselines/sdk/2.1.280/bash_tool.jsonl. That capture is 14 lines:
   the outbound initialize control_request, four hook system lines, the control_response, the
   outbound user prompt, the inbound init (counted apart), assistant text, assistant
   tool_use, a rate_limit_event, the inbound user tool_result, assistant text and the result.
   Its conversational frames are 1 prompt + 2 assistant frames + 2 tool frames (the tool_use
   and the tool_result) + 1 result = 6, and the model prints 6 for one call.
   backgrounded_bash_lifecycle.jsonl is 27 lines: 1 prompt + 4 assistant frames + 6 tool
   frames (three tool_uses and three tool_results) + 1 result = 12; the background-task,
   thinking_tokens and rate_limit_event lines are not conversational frames. The model's
   three calls give 12, and all six model.test.ts tests pass.

5. The numbers mean what the sentences say: FRAMES 12 and TOOL CALLS 3 and ROUND TRIPS 4 and
   TOOL FRAMES 6 for tool-heavy, 3 and 0 and 1 and 0 for quick; step 6 prints 1 + 4 + 6 + 1 =
   12 and 1 + 1 + 0 + 1 = 3; the challenge target is 12 and four calls (15 frames) clears it.

6. The color lock holds: cobalt marks the composer and socket at steps 1 and 2, teal the
   session, engine, tools, stream and frames, orange the tool result, result frame and
   transcript. Structural plates and bands stay clay and graphite, no structural mesh
   carries an accent, and light and dark keep the same accents.

7. Both modes tell the whole story: 2D and 3D draw all seven steps over one model and story,
   the mode switch keeps step, variant, theme and playhead, and the evidence holds 112 cells
   (2 widths x 2 themes x 2 variants x 2 modes x 7 steps).

8. The 1600 layout holds: the step 4 call track and the step 6 result chip clear the caption,
   and the caption is unclamped there (clientHeight equals scrollHeight at 83px). In 3D at
   step 4 the transcript node sits partly behind the floating caption with its label and
   callout visible, which is the overlay noted and accepted in the previous record.

## The page as a whole

The recorded evidence is intact against this artifact: all 112 shot hashes match the files,
there are no console errors, CSP violations or axe violations, keyboard, reduced motion, mode
switch, voice-led focus, DOM match, telemetry, challenge and callout checks pass, and 20
touch targets all meet 44px. A fresh build reproduces the page at
aadf9e8db91bc43553262bc5e3b566c2bc7932bbaa0b0df61f2b6f03d631c795 byte for byte, with the
rendered text at 0e3cdcf42a29ed0abfb2ed82c86eb52b7741857ba0dde947a766d6210337501f.

The artifact hash is aadf9e8db91bc43553262bc5e3b566c2bc7932bbaa0b0df61f2b6f03d631c795.
