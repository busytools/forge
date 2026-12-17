# Repetition-loop gate fixture

`take-1797354812955.wav` is the captured 16 kHz mono i16 audio from the dictation
diagnostics take `take-1797354812955` (2026-12-15 22:43 IST, forge 1.2.34), shared
by the maintainer for these regression tests on 2026-12-16. It is the take's exact
`output.wav`: 87.88 s, 1,406,080 frames, sha256
`fbe2c7f7be1b92cf2246ed1335e8d70d9edb11b9c5339611e19e53991afab414`.

The take landed a decoder repetition loop in window 1. The ignored gates in
`src/gates.rs` assert the engine recovers its lost tail on both the direct and
streamed paths with the real weights. `the_repetition_gate_fixture_is_the_known_take`
checks this file's bytes without weights.
