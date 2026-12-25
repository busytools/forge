# Models

The page that shows the three models forge runs on this machine - the
transcribing and cleanup models of the dictation engine, and the speaking
model the agent's replies are spoken with - what each one is, and its live
state. It
is a read-only status view: nothing on it installs, activates, removes,
sweeps, benches or records a model. It is drawn from one snapshot of the
`dictate_models` subject - `enabled`, `models_dir`, `in_use`, and `speaking`
(`enabled`, `models_dir`, `voices`, `voice`) - and redrawn from the update
stream after it. The drawing it is held against is
[web-models.html](./web-models.html), beside this page.

**Three roles, one page.** The transcribing and cleanup roles are the
dictation engine's; the speaking role is speech out, a Kokoro-82M ONNX variant
and the style files for its named voices. Every role's row is drawn the same
way - the spec's facts, the feed's measurement when it has one, the state
chip, and where the choice came from. The speaking model is installed from
the Hugging Face Hub rather than the transcribe feed, so its row's runtime
reads `onnx` and the feed carries no join for it. The page's name (`Models`) is
the page's, not a crate's: `forge-dictate` and `forge-tts` stay what they are.

**The feeds.** The catalogue the server holds is two listings together: the
transcribe feed, the transcribe.cpp catalogue - the ASR variants with their
sizes, licences, and measured speed and error - and the cleanup feed, the
Hugging Face cleanup listing - the llama.cpp normalizer quants and their
download counts. "The feed" on its own means the transcribe feed. A row joins
the catalogue when an entry in either listing names the same file, and a
model neither carries reads `not in the feed`; a cleanup entry carries no
speed measurement, so a joined cleanup row's second line draws its languages
alone.

It lives at `/models`, which is its own address rather than a session's: the
models belong to the forge, not to a seat, and the subject carries no slot.
The header's way back is the home.

**The read is the server's; the model lifecycle is the skill's.** The server
read is `Subject::DictateModels`, and its snapshot is four fields: `enabled`,
`models_dir`, `in_use` and `speaking`. The page dispatches no command: there
is no check, install, activate, remove, bench or record control on it, and no
refusal line for an action, because there is no action to refuse. The server
pushes changes on the same subject - `dictate_models_changed` with the
whole snapshot when the boot's model resolution lands, the catalogue lands
or the speaking install moves, and `dictate_availability` once when the boot
preflight finishes loading the dictation models, on success only. The page
applies the subject's patch frames (the moved fields) and asks for no read of
its own; a patch that skips a version makes the connection request one whole
read, and the page draws catching up meanwhile. The update's snapshot is not
what the page draws, and the server marks the subscribed subject dirty when an
update it covers arrives and sends the fields that moved as a patch. A
dictation model's per-state move sends
nothing, and a preflight that fails while loading sends nothing; a preflight
whose model resolution fails sends `dictate_models_changed` with an unchanged
snapshot, so the wire patch is empty. A dictation row's failed chip is
therefore seen only on a fresh read until another push lands, while a
speaking install's failure is pushed with `dictate_models_changed` like any
install move.
**Model lifecycle lives in the monthly `model-portfolio-review` skill**
(`.claude/skills/model-portfolio-review/SKILL.md`), the repository's
maintainer workflow and not shipped in an install: it explores and benches
candidates from the repository's dev tooling (its sweeps refresh the feed and
fetch candidates), records every cycle in `reports/model-portfolio-ledger.md`
under the project documents directory, and hands the maintainer a
recommendation. A switch is a `forge.toml` key (`[dictate] transcribe_model`,
`[dictate] cleanup_model` or `[tts] speaking_model`) and a restart.

## What it draws

| Region | Shows | Read from |
|---|---|---|
| Header | the brand mark, `forge`, the page's name over the subtitle `transcribing · cleanup · speaking`, and the way back to the home | `ClientSettings.mark` from the greeting; the route |
| In use | the `In use` heading with its mono tail `what forge runs on this machine today`, and one row per model in `in_use` - or the empty box when no model is in use | `in_use` |
| A model row | its role word, its file, the facts the spec declares, the feed's own measurement when it has one, the speaking row's voices line when `[tts]` is enabled, the source line, and the live state as a chip | `in_use`; `speaking` |
| Notes | the dictation note, naming its directory and how a download is checked, when `[dictate]` is enabled and its `models_dir` is set; the speaking note, naming its directory and the Hub install's check, when `[tts]` is enabled and its `models_dir` is set | `enabled`, `models_dir`, `speaking` |
| Route states | the one-line states the route draws: reading and refused before a record lands, catching up and an update this client cannot read at the top of the page's single `<main>` | the route (`Models.svelte`) and the subscription |

**A model in use is drawn from its spec.** The first fact line comes off the
`ModelSpec` - the size, the quant, the parameter count, the digest and the
licence it declares - and never off the feed, so a model the feed does not
carry still draws whole. A fact the spec declares none for is left off rather
than drawn as a placeholder. The digest in the first fact line is what the
resolved spec declares: a compiled pin prints its declared digest; a dictation
role resolved from its installed record (the store's row recording the
download, which stays after the file is gone) prints none, because the record
keeps no digest even where the cleanup feed publishes one; a config-keyed
cleanup model the boot resolved from the cleanup feed prints the cleanup
feed's published sha256 until the next restart resolves it from the record;
and the speaking row prints the digest of its install record, or of the
active variant's compiled spec when no install record exists.
The second line is the feed's: its runtime measurement and its languages when
the feed has a join for the file. A model with no join draws the runtime its spec
declares beside `not in the feed` rather than borrowing a measurement - the
speaking row's runtime is `onnx`. The role word is `transcribing`, `cleanup`
or `speaking`; a role this client is older than reads `model`, so the row is
still drawn rather than hidden.

**The speaking row carries the voices line** when `[tts]` is enabled:
`voices the model carries · reply voice <voice> · [tts] voice sets it`. The
reply voice is the configured `[tts] voice` id when one is set, else the
engine's `af_heart`. The line carries no count, and it draws whenever the
speaking role is on.

**The source line says where the model came from**: `compiled default` when
the engine's compiled pin sets it, or `pinned by [dictate] <key>` naming the
config key (`transcribe_model` or `cleanup_model`) that sets a dictation role;
the speaking role names `pinned by [tts] speaking_model`. A source outside
config and pin reads `set by another forge build` rather than claiming the
compiled default: the client and the server can be different forge builds,
and a `from` value this client does not know - a newer server's new tag, or
a v1.2.40 server's retired `installed` runtime pick - is named without
claiming a direction. On a v1.2.41 server the choice is the config key else
the compiled pin; nothing on this machine sits between them (a v1.2.40
server can still resolve an unpinned role to its retired runtime pick,
drawn `set by another forge build`).

**The chip is the live state, in the home's words.** A chip is a span, never
a control - the state marks carry the meaning as well as the colour: `waiting`
is an `off` ring, `verifying`, `fetching 42%` (the whole percent of the bytes
landed), `fetched` and `loading` are the live ring, `loaded` is an `ok` disc
and `failed` is the failed cross. A state this client has no case for is
narrowed once where the snapshot enters: `stateFrom` in `wire/models.ts`
narrows an object state (`downloading`, `failed`) or falls back to `pending`,
and `modelStateFrom` in `wire/types.ts` narrows the bare-string states
(`pending`, `verifying`, `fetched`, `loading`, `ready`) to a known one or
`pending`, the least-alarming answer, which the chip draws as `waiting`, so a
newer state never draws as a load the machine may not be doing.

**The notes are the directories and how a download is checked.** Under the
rows, the dictation note names the `[dictate]` models directory and says a
download is checked by its declared byte length and, where the resolved spec
carries one, its declared sha256 - a compiled default's own digest, or the
sha256 a cleanup feed's blobs publish when the boot resolves a config-named
model from the feed - and by the engine's own load; a dictation role resolved
from its installed record (the store's row recording the download) has no
digest to check, and the transcribe feed's files publish none. The speaking
note names the `[tts]` models directory and says the model installs from the
Hub, and the engine checks every file against the digest its entry declares
before it loads it. Each note is drawn only when its section is enabled and
the server reports a directory for it.

**Nothing in use is its own state.** With `in_use` empty - `[dictate] enabled`
unset and `[tts]` off - the block draws the empty box, whose copy names
`[dictate] enabled` only and says to add it and restart forge, and no notes
beside it rather than an empty directory line. `[tts] enabled` is what puts
a speaking row in use, so with `[dictate]` off and `[tts]` on the page draws
that row and the speaking note; the dictation note stays off with its
section.

**Nothing to press.** The only control on the page is the way back to the
home. The rows are cards rather than selectors, with no overlay button and no
controls inside them: a switch is a config edit and a restart, and the
monthly skill is where the recommendation that earns one is made.

## The states the page can be in

- **The ordinary case**: the three rows loaded, each with its facts, its
  source line and a `loaded` chip, with the two notes under them.
- **Nothing enabled**: `[dictate]` and `[tts]` both off. `in_use` is empty and
  the empty box draws, naming `[dictate] enabled` and saying to add it and
  restart forge; no note is drawn beside it.
- **Dictation only**: `[tts]` off. Two rows - transcribing and cleanup - and
  the dictation note alone; no speaking row and no voices line.
- **Normalizer off**: `[dictate] normalizer = false` draws one dictation row,
  transcribing only; `[dictate] cleanup_model` is inert and no cleanup row is
  drawn.
- **Mid-load**: the chip carries the state the preflight reports - `waiting`,
  `verifying`, `fetching` with its whole percent, `fetched`, `loading`. The
  preflight sends no per-model patch, so those chips are seen by any snapshot
  or patch read that lands while the preflight is still moving; a page that
  reads after the load lands on `loaded`.
- **Failed**: the chip draws the failed cross and `failed`; the rest of the
  row, its facts and its source line, still draws. A preflight that fails
  while loading sends nothing, and one whose model resolution fails sends an
  unchanged snapshot, so a dictation row's failed chip is seen only on a fresh
  read until another push lands; a speaking install's failure is pushed with
  `dictate_models_changed` like any install move.
- **A source outside config and pin** (a newer server's unknown `from` tag,
  or a v1.2.40 server's retired `installed` runtime pick): the line reads
  `set by another forge build` rather than naming the compiled default.
- **A role or state this client is older than**: the role draws `model` and a
  state outside the known set narrows once where the snapshot enters:
  `stateFrom` in `wire/models.ts` narrows an object state (`downloading`,
  `failed`) or falls back to `pending`, and `modelStateFrom` in `wire/types.ts`
  narrows the bare-string states (`pending`, `verifying`, `fetched`,
  `loading`, `ready`) to a known one or `pending`, which the chip draws as
  `waiting` - the page never hides a row it cannot name.
- **Reading**: connected, and the subject's snapshot has not landed. The page
  says it is reading (`Reading the models...`) rather than drawing an empty
  block.
- **Refused**: the server turned the subscription down, in its own words -
  `This forge would not answer for the models: <reason>`. The address is not
  what is wrong, so the way back to the home is not drawn.
- **Catching up**: the stream skipped a version. The record stays drawn and
  may be a beat behind while one whole read lands; the page says
  `Catching up with the server...` at the top of the page's single `<main>`.
- **Held unreadable updates**: one or more server updates for the models
  could not be read and were kept - `N server updates for the models could
  not be read and were kept` - drawn at the top of the page's single
  `<main>` above the record rather than dropped, and still drawn above a
  refused read's line.
- **A connection that dropped**: the Svelte app shell
  (`client/src/shell/Shell.svelte`) draws its connection line above the page
  from the page socket's status, and this one keeps what it last read.

## The pieces it takes from the pages beside it

- The header - the brand lockup, the page root's padding and the shared
  `header.top.pagetop` title-and-back chrome - from the home and the pages
  beside it.
- The band card's ground - the card's gradient ground in `web.css` - as the
  row's surface.
- The empty box from the home's own empty treatment (the shared `.empty`
  rules in `web.css`, drawn inside this page's root).
- The chip, at this page's scale, from the dictation panel's - as a state
  only: a span, never a button.
- The state marks from the shared vocabulary in `web.css`: the `ok` disc, the
  `live` ring, the `off` ring and the failed cross, with the reduced-motion
  rule that stops the live ring and leaves the accent as a solid border.
- The one-line pending treatment (`.models-page .pending`), from the session
  page's own, for reading, a refusal, catching up and the held-updates line.

## The two widths

The page is checked at **1600** and at **430**, against the drawing beside
it. At `web.css`'s 760 breakpoint the model row wraps: the role takes a line,
the chip takes the next, and the facts read last with the full file name.
Nothing overflows horizontally at either width.

## Touch

The only control is the way back to the home, and it takes the 44px target
under `@media (pointer: coarse)` - the shared rule covers a button and an
input, and the page adds the one target it cannot reach. No affordance lives
on hover alone.
