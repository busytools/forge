---
name: model-portfolio-review
description: Use when the monthly model review falls due, when the transcribe.cpp feed or the Hugging Face Hub publishes a candidate STT (transcribing) or TTS (speaking) model to evaluate, or when asking whether a better dictation or speaking model exists than the one forge runs.
---

# Model portfolio review

Keep the STT and TTS models improving on evidence, once a month: bench
autonomously, with the maintainer's call for the switch. Both directions are
covered - STT candidates for the transcribing role (the transcribe.cpp feed;
the cleanup role runs the live normalizer that Step 2's three questions
measure, and a switch sets its key, never a swept candidate) and TTS (the
speaking role, the Kokoro ONNX variants the engine loads) - and one ledger
records every cycle.

The transcribe.cpp feed is the STT catalogue; ASR is the transcribing role;
the normalizer is the cleanup role.

## Who runs it, and its cron

A cycle runs in a thread opened for it: the orchestrator's cron prompt opens
one labelled `model-portfolio-review-YYYY-MM` and names this skill. The steps
below that address the orchestrator - the cron check, the note with what
needs Ved's call, the restart after a switch - reach it with
`agents__send_message` from a thread. Run directly in the orchestrator's own
session: the cron check is the seat's own act, the note with what needs
Ved's call and the restart ask are put to Ved directly in that session, and
the orchestrator never messages itself.

- The orchestrator owns the monthly cron created with `cron__create`: schedule
  `30 15 1 * *` in host-local time (15:30 IST on the 1st of each month; forge
  evaluates a cron against the host's own timezone), its prompt opening the
  cycle's thread and naming this skill and the ledger. `cron__create` fires
  into the session that registered it, so the cron lives in the orchestrator's
  session, and only the orchestrator's own `cron__list` shows the project
  cron. On each run an orchestrator seat checks it and recreates it when
  missing or stale - a stale cron is one whose schedule is not `30 15 1 * *`,
  whose prompt no longer opens the cycle thread naming this skill and the
  ledger, or whose `next_fire` has passed by more than a cycle; a thread asks
  the orchestrator to verify the cron in the note step 7 sends with
  `agents__send_message`, since a thread's `cron__list` shows only its own
  crons.
- The ledger is `reports/model-portfolio-ledger.md` under the project
  documents directory (the derived per-project directory beside the
  transcripts and memory, defined in `docs/book/src/configuration.md` under
  `document_roots`), which carries every prior cycle's report. Read the
  ledger there and read the committed trend file
  `crates/forge-dictate-bench/bench/<machine>.toml` in the main checkout,
  never in a thread worktree: the trend bench rewrites its file relative to
  the crate's manifest directory, so running `just bench` in a thread worktree
  would write a copy. `<machine>` is the host's hardware-model slug (e.g.
  `mac16-9` for `Mac16,9`), one file per Mac.
- The report is the reviewable document handed to Ved through
  `documents__hand_off`, carrying that cycle's ledger entry, tables and
  recommendation: the ledger is the only file a cycle keeps, and each report
  is its ledger entry.
- If the ledger's last entry is more than one cycle old, record the missed run
  in the next entry and continue. A first run with no entry writes the
  baseline below.

## Inputs, re-read every run

Nothing comes from memory. Read:

- the ledger, which carries every prior cycle's report;
- the bench cache under `<app-support>/dictate-bench/`
  (`~/Library/Application Support/forge/dictate-bench/` on macOS):
  `tested.json`, `results.json`, `live-results.json`, `voice-results.json`,
  `voice/` and `public-corpus/`;
- the three live models: the bench dry runs resolve them off a copy of the
  live store. `just voice-sweep-dry` prints the live speaking variant with its
  source (`config` or `pin`), the engine's ONNX variants and what a run would
  fetch and score. `just dictate-sweep-dry` resolves the live transcribing and
  cleanup roles (it fails naming the key and variant when a configured variant
  is not installed) and prints the feed's candidates against the tested state.
  `settings__get` (with `settings__index` to find the keys) answers
  `dictate.transcribe_model`, `dictate.cleanup_model` and `tts.speaking_model`;
  `set: false` means the compiled default, and for `[tts]` the model name
  `hexgrad/Kokoro-82M` resolves to the compiled pin `kokoro-82m-int8`;
- the transcribe.cpp feed and the Hugging Face Hub;
- the committed bench trend file.

## First run

With no ledger entry yet, write the baseline entry before any comparison: the
three models in use - variant and file, size, quant, params, licence and
source (the config key that names it, or the compiled default). The facts
come from the compiled pins in `crates/forge-dictate/src/config.rs` and
`SpeakingVariant::spec()` in `crates/forge-workspace/src/tts.rs`, with the
feed or Hub entry for a variant's name; the entry also carries the committed
fixture-bench trend file `crates/forge-dictate-bench/bench/<machine>.toml` as
the drift baseline, any sweep and voice results already in the bench cache,
and the statement that no comparison has been run yet. Hand it with the
report.

## Process

**Preconditions.** Every recipe except `just voice-sweep-dry` needs
`[dictate] enabled = true` and the live pair (the transcribing and cleanup
models the config runs) resolvable: every config-keyed variant of a role the
config runs installed (`transcribe_model` always, `cleanup_model` only while
`normalizer = true` - the key is inert otherwise), with `just
dictate-sweep-dry` failing naming the key and variant when one is missing.
The runs that load the live pair - `just bench`, `just dictate-sweep`, `just
dictate-sweep-live` and `just voice-sweep` - also need the live pair's model
files on disk; `just bench` needs `[dictate] normalizer = true` because it
measures both roles; and `just voice-sweep` additionally needs `[tts]
enabled = true` and a recorded live speaking install. `just voice-sweep-dry`
runs either way and prints which speaking condition is off or missing.

1. Diff since the last exploration. `just dictate-sweep-dry` refreshes the
   feed, diffs `(variant, quant)` against the tested state in the bench
   cache, and prints the candidates and why anything was left out; with
   `DICTATE_SWEEP_DIRECT` set to any value (the code reads presence, not
   `=1` alone) the dry run also prints the direct-Hub fallback's hits,
   unverified, and in `just dictate-sweep` the direct hits are tried only
   when the feed selected no candidates (the fallback for a week the feed has
   nothing new), each passing the load smoke. `just voice-sweep-dry` prints
   the engine's ONNX
   variants, whether each is measured on the current public corpus, and what
   a run would fetch and score - downloading nothing. Read both against the
   ledger's last entry.
2. STT exploration and bench. `just dictate-sweep` takes at most two
   candidates within the download budget `DICTATE_SWEEP_BUDGET_BYTES` (default
   2 GiB), downloads each into the bench cache - never into the models
   directory - runs the load smoke, and benches what loads over the saved
   takes and the known-word tiers (the existing read-aloud recordings and the
   bundled public slice). It answers three questions per candidate: the
   candidate with the normalizer against the live ASR, the candidate without
   the normalizer against the live ASR plus normalizer pair, and whether the
   normalizer improved it. Results land in `results.json`; nothing switches a
   role. A candidate that fails the load smoke is reported unloadable and
   deleted, never benched. `just dictate-sweep-live` benches the installed
   live pair alone (its results are `live-results.json`) when a delta needs
   explaining.
3. TTS exploration and bench. `just voice-sweep` fetches each candidate model
   the engine loads (`kokoro-82m-fp32`, `kokoro-82m-fp16`, `kokoro-82m-int8`)
   into `<bench cache>/voice/` when it is absent there, verifies its declared
   sha256, benches the speaking loop over the bundled public corpus against
   the live dictation pair, and writes `voice-results.json` keyed by variant
   and corpus digest; a variant already measured on the current corpus is
   kept, not re-run. A candidate the run cannot measure is reported as not
   measured with its reason. `just voice-sweep` exits non-zero when any
   candidate was not measured, printing `not measured: <reason>` lines; that
   exit is that outcome, not a failed sweep - record the printed reasons in
   the ledger and continue with the candidates that were measured. The
   engine loads only the three Kokoro ONNX
   variants `just voice-sweep-dry` lists; a TTS model family outside them
   (for example a non-Kokoro family surfaced on the Hub) is named in the
   report as needing engine work and is never benched or proposed as a
   switch.
4. Drift. `just bench` runs the 15-clip fixture corpus through the whole
   dictation pipeline, measures the models the live roles resolve to, never
   fetches, and rewrites `crates/forge-dictate-bench/bench/<machine>.toml`
   under its deadbands. Report the delta against the committed file; when the
   file changed beyond its deadbands, name it as dirty in the report with its
   diff and do not commit or revert it on your own.
5. Recommendation. Compare each candidate against the model in use on the
   same corpus only; state the evidence, the scope (what was scored, what was
   not) and the exact key to set for the switch. State a licence as a fact,
   never filter on it. Report a figure a run did not measure as not measured,
   never as zero.
6. Ledger. Append one entry to `reports/model-portfolio-ledger.md`: date,
   window and inputs read, what was explored and found, the bench tables, the
   drift delta, the recommendation, decisions, changes made, deferred items,
   and what to watch next cycle.
7. Report. Hand Ved the report through `documents__hand_off` - the ledger
   entry, the tables and the recommendation - and post one note with what
   needs his call: to the orchestrator with `agents__send_message` from a
   thread, and to Ved directly in an orchestrator run.

## On Ved's decision (apply)

- Switch a role only on his yes. Write the key with `settings__set`
  (`dictate.transcribe_model`, `dictate.cleanup_model` or
  `tts.speaking_model`); the held write is the approval card. Then ask for the
  restart - these keys are restart-only: `agents__send_message` the
  orchestrator from a thread, or put it to Ved directly in an orchestrator
  run.
- After the restart, wait for the install - the condition differs by role.
  The store's install record is the row recording a download; it stays after
  the file is gone, so the dry runs can report a variant whose model file is
  missing.
  - a dictation key on a fresh machine is fetched and recorded by the boot
    preflight first - wait until the restart has completed,
    `just dictate-sweep-dry` resolves the live roles without error and names
    the live files (before the install it fails naming the key and variant as
    not installed; a variant whose kept record outlived a deleted file
    resolves early, so check the file it names is on disk in the models
    dir), and `settings__get` shows the key set;
  - a speaking switch is installed by the boot's voice prewarm, so wait
    until `just voice-sweep-dry` reports `install record present` for that
    variant and its model file is on disk in the models dir (a kept record
    reports present before the file lands), and `settings__get` shows the
    key set.
- Rerun `just bench` as the post-switch drift check, and record the switch
  in the ledger.
- Remove only on his word, and only once nothing resolves to the file: no
  config key names its variant and it is not a compiled default the role
  falls back to, because the boot re-fetches a keyed variant whose file is
  gone. Switch the key to the model that should run with `settings__set`, or
  clear it with `settings__unset` to return the role to its compiled default,
  on Ved's word, and restart. Read `[dictate] models_dir` / `[tts] models_dir` with
  `settings__get`; an unset key answers "not set", and the files then live in
  the platform cache directory (`~/Library/Caches/forge-dictate` for
  dictation, `~/Library/Caches/forge-tts` for speaking on macOS).
  `just dictate-sweep-dry` prints the live transcribing and cleanup files
  and lists any installed dictation file no live role uses under
  `installed but not in use:`, the candidates to consider deleting. The
  listing comes from the installed records, so a deleted file's kept record
  keeps its name in it; delete only a file still on disk. For speaking, `just
  voice-sweep-dry` names the live variant and the `SpeakingVariant` entries in
  `crates/forge-workspace/src/tts.rs` name each variant's `file`.
  The style files under `voices/` are shared by every installed speaking
  variant, so delete none of them while any speaking variant's model file is
  on disk (only once no speaking variant's model file remains may `voices/`
  go);
  delete the model file and name what was removed in the report. The
  installed record is the store row recording a download, which the bench
  and boot read; it stays - harmless once nothing resolves to its variant,
  since nothing runs it.

## Autonomy

- Alone: explore, download into the bench cache within the budget, the load
  smoke, bench, drift, the ledger, the report and the recommendation.
- Wait for Ved: any model key write, any restart, any removal, anything that
  changes what runs.

## Rules that keep it honest

- Never write the live store. Candidate weights land in the bench cache, never
  in the models directory; the live roles resolve through the `just` tooling,
  which reads a copy of the store. The one thing the STT sweep installs beside
  the models is the bundled public slice it scores.
- A licence is stated as a fact, never filtered on.
- A figure a run did not measure is reported as not measured, never as zero;
  what was not scored is named.
- Counts are facts.

## Improve this skill

Record what the run missed or what a verdict got wrong, and update this file
in the same change that fixes it.
