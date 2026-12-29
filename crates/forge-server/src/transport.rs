//! The socket a client speaks to, and what a connection needs to answer it.
//!
//! One route, `/socket`, at the address the caller bound. Every connection
//! gets its own subscription, so a second client changes nothing about the
//! first. **Every subscriber is delivered every update; the connection then
//! filters to the subjects it asked for**, which is what makes subject
//! delivery correct and why the fan-out shares one update rather than copying
//! it per reader.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use axum::Router;
use axum::routing::get;
use forge_primitives::{Message, SessionSlot};
use tokio::net::TcpListener;

use crate::live::Live;
use crate::surface::ViewSurface;
use crate::work::WorkCache;
use crate::{SeatUpdate, SessionUpdate};

pub mod batch;
mod connection;
pub mod conversation;
pub mod envelope;
pub mod frame;
mod origin;
mod probe;
pub mod upload;
pub mod wire;

/// The protocol this server speaks.
///
/// Fixed rather than negotiated: the server and the core change far more
/// slowly than a client's visuals do, so a client either speaks this or it
/// does not, and a mismatch fails plainly instead of silently.
///
/// Named here rather than in `connection.rs` so the socket's recorded
/// contract is filed under it: a bump looks for a record directory that is
/// not there and fails, which is the honest answer for a client that would
/// refuse the connection anyway.
///
/// **Renaming an update is a bump.** A variant's name is the tag it crosses
/// under, so a client that knows the old one narrows the frame to nothing and
/// drops it silently - which is what a version the server bumps exists to
/// prevent, since the skewed pair is real: the desktop client ships
/// separately from the binary. `slack_draft_expired` became
/// `slack_draft_resolved`, and `baselines/socket/1/` keeps the older tag as
/// the record a v1 server emitted. Nothing reads a past version's directory:
/// it is an archive, and its staleness is the point rather than a fault.
///
/// **Removing an update is a bump too, and v3 is one.** The peer surface
/// collapsed to `agents__send_message`, which retired
/// `peer_inflight_stats_changed` along with the per-seat counters and the two
/// agent-row fields that carried them: a subscriber that still expects the
/// variant would wait for a badge that never moves again. `baselines/socket/2/`
/// is the record a v2 server emitted.
///
/// **v4 is a bump for the greet's settings and for the binary path.** The
/// greeting's `settings` gains the `[dictate]` axes a capturing client starts
/// on, `Command` gains `dictate_stream`, and the socket now takes binary
/// messages as dictation frames - a whole message kind a v3 client has no
/// vocabulary for. `baselines/socket/3/` is the record a v3 server emitted.
///
/// **v5 is a bump for the take's owner.** A take belongs to the connection
/// that started it: every `Dictate*` update is forwarded to that connection
/// alone, a second take on the seat is refused by name, and a connection
/// going away DROPS a take still capturing rather than submitting what
/// arrived; a take already submitted is left to land, which is the close
/// rule today (it narrowed later without a wire change). The
/// record's `composer` loses its `take` and `notice` for the same reason -
/// a take's meter, phases and words are not a fact any other reader may
/// draw. `baselines/socket/4/` is the record a v4 server emitted.
///
/// **v6 is a bump for the browser's ask and answer.** The socket gains its
/// first request in the server-to-client direction: `browser_ask` carries one
/// tool call to whichever client holds the browser role, `browser_answer`
/// carries the result back under the same id, and a subscription declares
/// whether a client can host that role at all. A second binary frame kind
/// joins the dictation frames - a browser answer's image bytes, under its
/// answer's id - so a client with no vocabulary for any of it would read
/// frames as nothing rather than as news. `baselines/socket/5/` is the record
/// a v5 server emitted.
///
/// **v7 is a bump for the browser's hand-off field and for the models read's
/// own shape.** The hand-off's `context` is renamed `profile`, and a
/// proposal's `candidate` is now `candidates`, ranked rows rather than the
/// one the server picked, while the in-use row's `sha256` is nullable where
/// an installed model publishes none. The first two are renames a v6 client
/// reads as nothing, and the third is a value it dereferences (`slice`), so a
/// same-version skew is a client that throws while drawing rather than one
/// that shows less. `baselines/socket/6/` is the record a v6 server emitted.
///
/// **v8 is a bump for the board's own read.** A project's `tasks` is renamed
/// `rows` - each row is its task plus worked time, ages and marks - a row's
/// `estimate` is an object where a v7 server sent a string, and `artifact` is
/// gone, folded into `links`. The rename is what makes this a bump rather than
/// an addition: a v7 client reads `row.tasks.map(...)` and throws on
/// `undefined` while DRAWING, so a same-version skew would be a page that
/// never lands rather than one that shows less. `baselines/socket/7/` is the
/// record a v7 server emitted.
///
/// **v9 is a bump for the board's own subject (#2517).** A project's `rows`,
/// `crons` and `connectors` left the home's project row for a `board` subject
/// of their own, and the home's fleet rows gained `rows` for the header's
/// total. Both directions break silently on a same-version skew: a v9 client
/// asking a v8 server for `board` gets that subject back as an unknown
/// message, and a v8 client reading a v9 home finds no `rows`, `crons` or
/// `connectors` under its projects - it draws an empty board and a zero total
/// until the greeting's version turns it into the notice.
/// `baselines/socket/8/` is the record a v8 server emitted.
///
/// **v10 is a bump for the browser's move to the server.** The browser role
/// and its ask/answer pair are gone: a client attaches to a profile's
/// browser as a viewer, sends gestures and takes the controller role, and
/// receives encoded frames as binary messages. A v9 client would send
/// `browser_answer` to a server that never asks, and the two would sit
/// across the socket unable to drive a browser at all.
/// `baselines/socket/9/` is the record a v9 server emitted.
///
/// **v11 is a bump for the browser's tabs.** A viewer attaches to a tab
/// rather than a profile, the profile verbs are gone, and a strip reads a
/// `browser_tabs` list instead of `browser_profiles`. A v10 client would
/// send `browser_profiles` and a `profile` name a v11 server no longer
/// answers, and would pair every surface state against the wrong tab.
/// `baselines/socket/10/` is the record a v10 server emitted.
/// The tab on a file ask and on a download are additive fields under v11: a
/// v11 client ignores what it does not know, so no reader is left holding a
/// value it cannot draw, and the version stays.
///
/// **v12 is a bump for the client's `showing` message.** A seat's diamond,
/// failure mark and death trace are spent by the seat being shown on screen,
/// not by a subscription to it, so a client that keeps every visited seat
/// subscribed spends nothing until the reader opens one. Both directions
/// break silently on a same-version skew: a v11 server reads `showing` as a
/// message it does not know and answers an `error` naming `client_message`,
/// and a v12 server beside a v11 client never learns what is on screen, so
/// no seat is ever attached and no mark is ever spent - the rail keeps
/// diamonds the reader has already looked at. `baselines/socket/11/` is the
/// record a v11 server emitted.
///
/// **v13 is a bump for a hand-off's answer.** The answer carries what it
/// means, the door in the client that sent it and the connection that
/// carried it, in place of the bare `done` flag. A v12 client's answer names
/// only `done` and cannot be decoded, so **nothing refuses the connection**
/// (the endings it draws are ignored safely), and its answer comes back as
/// a dispatch refusal, which a client draws where the answer came from: the
/// command frame is recognised by its kind even when its body no longer
/// parses, so the person is told the prompt is still waiting instead of
/// losing the answer to the console. `baselines/socket/12/` is the record a
/// v12 server emitted.
///
/// **v14 is a bump for a web client's perf batch.** `client_perf` carries the
/// records a page measures, so a client with no shell to write them still
/// produces its own diagnostics. It shares a number with nothing: v13 was
/// already the hand-off answer's, and two schemas cannot answer to one
/// protocol. A v13 server reads the batch as a message it does not know and
/// answers an `error` naming `client_message`, which the page's own error
/// path takes as a refused subscribe: an in-flight read can be marked
/// refused while the connection stays up. `baselines/socket/13/` is the
/// record a v13 server emitted.
///
/// **v15 is a bump for the browser frame's header.** It grew from 14 to 18
/// bytes: the page's own viewport rides beside the encoded pixels, so a
/// viewer maps a gesture through the picture it draws rather than sending it
/// 1:1 into a page laid out at another shape. A v14 client splits the header
/// at the old offsets and reads the four new bytes as the head of the WebP,
/// so its decoder fails and the surface draws nothing at all - a silent
/// blank, which is exactly what the greeting's version is for.
/// `baselines/socket/14/` is the record a v14 server emitted.
///
/// **v16 is a bump for a renamed composer field.** The record's
/// `composer.compacting` became `composer.machine`, which names a handoff
/// beside a compaction. A v15 client reads no `compacting` and draws a live
/// composer through a compaction it cannot see - the same silent wrong state
/// a growing header caused at v15, reached by a rename instead. The new
/// client reads the old name as a fallback, so a v15 server beside it still
/// stands the box down; the bump is what tells an old client its server has
/// moved. `baselines/socket/15/` is the record a v15 server emitted.
///
/// **v17 is a bump for the replay sub-protocol's removal.** The transport's
/// held copy is the one conversation a seat has: `HistoryReplayed` and the
/// `ReplayConversation` command it answered are gone, and `AuthRequired`
/// goes with the event that never produced it. A v16 client holds both names
/// in its replace list and its composer record; neither frame arrives, so it
/// draws a seat that never re-reads rather than one that breaks - which is
/// why the bump, not the client's decode, is what tells it the server moved.
///
/// **v18 is a bump for the settings frame.** `settings` carries the whole
/// effective config, pushed once after the greeting and again after every
/// applied reload. A v18 client's settings page waits for it, so a v17
/// server's silence would draw as a page that never loads rather than as a
/// version skew; the bump is what names the mismatch. `baselines/socket/17/`
/// is the record a v17 server emitted.
///
/// **v20 adds the liveness pair.** `ping` and `pong` are new variants rather
/// than fields, and a server older than them answers a probe as a message it
/// does not know - one `error` frame per probe - so the numbers move.
///
/// **v21 is a bump for the settings editor.** `settings_edit` is a batched
/// save and `settings_refused` is the frame that answers one that wrote
/// nothing; a v20 server reads the save as a message it does not know and
/// answers an error no page can attribute, and a v20 client would not read
/// the refusal. `baselines/socket/20/` is the record a v20 server emitted.
///
/// **v22 opens a hand-off by page.** `browser_view_page` is a new variant, and
/// a v21 server reads it as a message it does not know: a hand-off whose tab
/// number outlived its host would fail to open at all rather than open the
/// wrong tab, so the numbers move. `baselines/socket/21/` is the record a v21
/// server emitted.
///
/// **v23 takes a voice preview.** `voice_preview` is a new command variant,
/// and a v22 server reads it as a message it does not know: a page that asked
/// to hear a voice would be answered by an error rather than by one. The
/// speaking read's fields ride along without moving the number, because a
/// client older than them draws the role it always drew. `baselines/socket/22/`
/// is the record a v22 server emitted.
///
/// **v24 answers a document hand-off explicitly and lands its threads.** A
/// hand-off ends on `approve` or `feedback` with a note rather than a bare
/// `done`, and a document read's threads carry the `resolution` that places
/// each one in the document as it reads now. A v23 client already ignores a
/// field it does not know, so the landing rides along; the ENDING is the
/// break - it reads `approve` as a command answer no page can attribute -
/// and the two halves move together. `baselines/socket/23/` is the record a
/// v23 server emitted.
///
/// **v25 is a bump for the Slack draft's answer.** `respond_slack_post`
/// carries an answer now rather than a boolean: the reader can send a held
/// draft back with words for the agent, and `slack_draft_resolved` gains the
/// `sent_back` ending. The draft's payload replaces `tool` with `operation`,
/// because one `slack__edit` is a replacement or a deletion and one
/// `slack__react` adds or removes - a card words its verbs from what will
/// happen. A v24 server reads the new payload as a command it cannot decode,
/// and a v24 client sends the old one this server refuses, so the numbers
/// move. `baselines/socket/24/` is the record a v24 server emitted.
///
/// **v26 holds a config write for the reader.** `respond_settings_write` is a
/// new command variant, and the settings MCP tools park a write as a
/// `settings_write_pending` update a v25 client has no vocabulary for: it
/// would read the parked write as nothing, and the agent's call would wait on
/// a dock nobody draws. `baselines/socket/25/` is the record a v25 server
/// emitted.
///
/// **v27 drops the handoff row from the conversation record and the prompt
/// origin from the wire.** The record's `handoff` field was what a client
/// drew the block from; the block is gone, so the field goes with it - a v26
/// client reading a v27 record draws no block from it, and one that watches
/// the swap still receives the `handoff` update and draws its own block from
/// that, because it is the old client - though the record no longer carries
/// the judgment turn, which only that block read. `ChatAppended.origin` and
/// `PromptUnder.origin` were the dispatch-time row's bookkeeping; the row is
/// drawn when the CLI takes the prompt (`started`), which can be inside the
/// running turn when the CLI absorbs it, so nothing carries an origin. A v26
/// client reads both fields as absent; its dispatch row and its echo are that
/// client's own code, and a core-answered command leaves its echo standing
/// because that client has no answered-command set.
/// `baselines/socket/26/` is the record a v26 server emitted.
///
/// **The held Slack draft's new fields did not need a v28.** `thread` and
/// `tagged` are additive under the rule below: a v27 client ignores them and
/// draws the raw ts it always drew, so `baselines/socket/27/` is re-recorded
/// in place rather than a v28 directory being cut.
///
/// **v28 holds a vault call for the reader.** `respond_vault_ask` is a new
/// command variant, and the vault family parks a call as a
/// `vault_ask_pending` update with a `vault_ask_resolved` ending that a v27
/// client has no vocabulary for: it would read the parked call as nothing,
/// and the agent's call would wait on a dock nobody draws.
///
/// **v28 also adds the terminal's binary kinds and commands.** A v27 client
/// reads tag 4 as an unknown binary frame, reports it and drops it, which is
/// a silent blank surface rather than a refusal - the same ground v4 named
/// for dictation's binary kind. The attach, detach, resize, pause and close
/// messages, the `respond_terminal_hand_off` command and the `terminal`
/// field on the session record ride with it.
/// `baselines/socket/28/` is the record a v28 server emitted.
///
/// **v29 moves a held settings write to a batch.** `settings_write_pending`'s
/// `ask` carries `edits`, one entry per key, where a v28 client reads the
/// flat `key`, `current`, `proposed` and `unset` and draws an empty card it
/// could approve blind. `baselines/socket/29/` is the record a v29 server
/// emitted.
///
/// **v30 adds the biometric proxy's server surface.** The app-level
/// `biometric_enrol`, the update-only `biometric_rewrite`, `biometric_release`,
/// `biometric_revoke` and `vault_enrolment_material` commands, the app-level
/// `vault_lock`, and the
/// slot-less `biometric_enrolments_changed`, `vault_rotated` and
/// `vault_lock_changed` updates. A v29 server cannot decode the commands at
/// all, and a v29 client has no vocabulary for the updates: a settings page
/// beside a v29 server would draw no enrolment list and would never learn one
/// changed, and no client would rewrite its sealed bytes or follow a lock.
/// `baselines/socket/30/` is the record a v30 server emitted.
///
/// **v31 names every ask kind.** A roster row's `pending` was `question`,
/// `permission` or `hand_off`; it is now one kind per ask source, so the
/// needs-you line can say what the seat actually waits on: `slack_draft`,
/// `browser_hand_off`, `terminal_hand_off`, `document_hand_off`,
/// `settings_write` and `vault` replace the shared `hand_off`. A v30 page
/// narrows each new spelling to `permission` and draws the wrong words, and
/// a v30 shell refuses the row outright and drops that seat's notification;
/// the old `hand_off` is gone, so the two halves move together.
/// `baselines/socket/31/` is the record `record_dir()` requires for the
/// current version - it is byte-identical to 30 because the census holds
/// enum and field names rather than values, so it does not itself evidence
/// the widened kind.
///
/// **v32 adds the shared-file upload.** The app-level `file_upload_begin`,
/// `file_upload_resume` and `file_upload_end` commands, and the `6` binary
/// frame kind a share's chunks cross as. A v31 server refuses the kind and
/// drops every chunk (a binary frame answers nothing), so a v31 client's
/// upload would end against an upload it never fed; the two halves move
/// together. `baselines/socket/32/` is the record a v32 server emitted.
///
/// **v33 is a bump for the browser keyboard's focus answer.** `browser_view`
/// gains `editable`, and the same change removes the client's
/// raise-the-keyboard-on-every-tap fallback for the clients that read it: a
/// v33 client against a v32 server reads no field, and a phone that follows
/// focus alone would never type into the in-app browser again. The client
/// keeps the old every-tap behaviour when the field is absent, so the skewed
/// pairing still works - but the greeting's skew notice is what names it, and
/// the halves should not ship apart. `baselines/socket/33/` is the record a
/// v33 server emitted.
///
/// **v34 moves a take onto its own subject.** The `Dictate*` family - a
/// take's start, its meter, its phases and the end that settles it - no
/// longer rides a seat's subscription: it rides the connection's own
/// `dictate` subject, one per client, answered with an empty snapshot and
/// written ahead of the seat's bulk. A v33 client subscribes no such subject
/// and draws no take at all, and a v34 server stops sending the family on the
/// seat, so the two halves move together. The frames themselves are
/// unchanged. `baselines/socket/34/` is the record a v34 server emitted.
///
/// **v36 is the message lifecycle's.** One lifecycle for a message: a
/// queued send is the CLI's own `started` row, and a stop-hook batch draws
/// as one frame. `baselines/socket/36/` is the record a v36 server emitted.
///
/// **v37 is the delta stream.** A subscribe answers with its record and the
/// version it stands at, and every change after that is a patch carrying only
/// the fields that moved, each the next number; nothing is re-sent on a
/// clock. A v36 client has no vocabulary for the version or the patch, so it
/// draws the answer and never updates again; the two halves move together.
/// `baselines/socket/37/` is the record a v37 server emitted.
///
/// **v38 is the task board's retrofit.** A row gains `kind`, `cadence`, its
/// `request` record and its `version`, and the window's fields, loses `attempt`,
/// and the board's marks drop from seven to five: `no_movement` folds into
/// `stale` and `waiting_too_long` into `overdue`, each row carries
/// `owner_live` and the derives the digest's item lines read, and a terminal
/// row carries no marks at all. A v35 client reads the two gone marks as
/// absent and draws no chip for them, so it would under-report a stalled
/// row; the two halves move together. `baselines/socket/38/` is the record a
/// v38 server emitted.
///
/// **v39 is the cron block's.** A fired prompt's schedule rides its row as a
/// `cron` field, on the live frame and on the row a reload reads off the
/// transcript, and the separate `cron_prompt_appended` frame and the page's
/// `cron_names` map are gone. A v38 client knows the frame the v39 server
/// stops sending and not the row field, so it draws a fired prompt as the
/// reader's own text row - the block is lost, never the row - and the two
/// halves move together.
/// `baselines/socket/39/` is the record a v39 server emitted.
///
/// **v40 is the vault cut's.** A held vault call's draft gains `destination`
/// (where a reveal's plaintext lands), the family's tool list loses
/// `vault__totp_code` (a computed code is a `fields` entry on `vault__get`)
/// and gains `vault__fill`, and the socket gains `vault_enrolment_claim`: a
/// client that holds an enrolment names the device id and purpose it sealed,
/// the server checks that row, marks the connection even while the session is
/// locked, and delivers `vault_rotated` only to claimed connections. A claim
/// that lands while the session holds a token is handed it, so a client
/// holding this run's material reseals from it and one that restarted
/// without material keeps it for its next release. A v39 client would never
/// rewrite a rotated sealed blob, so it would fall back to the password on
/// its next start; the two halves move together.
/// **v41 adds `reviews_changed`.** A review store write - a thread written,
/// deleted or re-stated, or a review sealed - now announces `(project,
/// branch)`, and a connection holding the scope's seat re-reads it. No
/// client's review page needs a whole read to see a second client's write.
/// `baselines/socket/41/` is the record a v41 server emitted.
///
/// **v42 removes the settings page's save wire.** `settings_edit`,
/// `settings_saved` and `settings_refused` are gone: the page was their only
/// caller, and the settings MCP family's held write is the surviving writer.
/// A v41 client's save is a message this server refuses, and a v41 server
/// answers a v42 client's frames as it always did - so the two halves move
/// together. The `settings` frame and the greeting's `[client]` axes are
/// unchanged. `baselines/socket/42/` is the record a v42 server emitted.
///
/// **v43 is the engine flip's.** The seat record's and the session header's
/// `engine` carry `"cli"`/`"forge"` with `null` for the built-in engine,
/// replacing `"default"`/`"forge"`; the field and its nullability are
/// unchanged. The seat record narrows to no chip in either direction: a v42
/// client reading `"cli"` maps it to no engine and draws none, and a v43
/// client reading a v42 `"default"` does the same. The session header keeps
/// the raw string on both sides: a v42 client parses it as text and its
/// rail footer draws `engine cli`, and a v43 client reading `"default"`
/// draws `engine default`. So the skew costs a chip and a footer word
/// rather than the connection - but the two halves now state different
/// numbers, which is what makes a mixed install visible.
/// `baselines/socket/43/` is the record a v43 server emitted.
///
/// **v44 is the orchestrator/thread rename.** The project seat's reserved
/// label becomes `orchestrator`; the task wait kind serializes as
/// `"orchestrator"` and the evidence claim as `orchestrator_verified`; the
/// view verb `workers` becomes `threads`; the home payload's `live_workers`
/// becomes `live_threads`; the capacity `cap_source` reads `max_threads`;
/// and the command and event snake_case keys follow their variants
/// (`spawn_thread`, `despawn_thread`, `close_thread`,
/// `thread_status_changed`, `thread_spawn_failed_notice`). New and resumed
/// sessions carry the `forge:thread:` transcript tag. `baselines/socket/44/`
/// is the record a v44 server emits.
///
/// **v45 is the dead wire's.** Four `SessionUpdate` variants with no sender
/// left are gone - the three plugin frames since the terminal removal, the
/// fatal frame since the dead-wire surface came out - along with the client
/// readers that could never fire; the home read loses its always-null
/// `fatal_error`; `ConnectionFailed` loses `fatal`, which was always false;
/// `ThreadStatusChanged` loses `worktree`; `Spawning` loses `project_name`,
/// `cwd` and `display_name`. Nothing a client draws changes: every removed
/// frame had no producer, the home's `fatal_error` readers go with the frame
/// they could never receive, and the other removed fields had no client
/// reader. `baselines/socket/45/` is the record a v45 server emits.
///
/// **v46 removes the settings page's residue.** The app-level
/// `biometric_enrol`, `biometric_revoke`, `vault_unlock` and
/// `vault_enrolment_material` commands and the seat-routed `voice_preview`
/// are gone - no shipped client has sent any of them since the settings
/// page's removal (2026-12-04) - and the home read drops its `biometric` and
/// `vault` fields with them. A v45 server refuses a v46 client's copy of
/// each command as a dispatch refusal that names the restart, and a v45
/// client reading the v46 home snapshot draws neither field's absence as
/// anything (it drew nothing from them); the numbers still move, because the
/// click a stale page would send is a refusal now. `baselines/socket/46/` is
/// the record a v46 server emits.
///
/// **v47 is the user attachment's picture.** The user turn's display block
/// now carries the image's base64 (`source.data`) so the attachment row can
/// open onto it, the same shape a tool result's image already crosses as; a
/// document's block stays stripped with its measured size, and an image the
/// wire sent without a payload draws the mime-and-size line it always did.
/// The shape comes from the reference CLI's image-only user message, whose
/// frames also enumerate that CLI's own tool-result image metadata:
/// `/tool_use_result/file` gains `base64`, `dimensions`, `originalSize` and
/// `type` with a nested `dimensions` block, and a tool result's nested image
/// adds `/message/content[]/content[]/source`. The page reads that nested
/// source - it is the tool-result picture it already drew - and treats the
/// `tool_use_result` metadata as opaque; `totalLines` stays in the record. A
/// v46 client reading a v47 frame draws the text line (it never rendered the
/// payload), and a v47 client reading a v46 frame does the same, so the skew
/// costs the picture and not the row. `baselines/socket/47/` is the record a
/// v47 server emits.
///
/// **v48 removes the voice preview's last field and two dead tool-call
/// fields.** The speaking read loses its always-null `preview_error`: the
/// command that could set it went in v46, no server has written a value
/// since, and no shipped client reads it. The serialized `ToolCall` shape
/// loses `output_metadata` and `task_metadata`, which were always `null` -
/// nothing built a value for either - and the dead preview service and
/// metadata types go with them. The numbers move because all three were
/// part of the shape a v47 client decoded; a v47 client reading a v48 frame
/// draws the same speaking role and tool-call rows it already drew, with
/// nothing missing from any page. `baselines/socket/48/` is the record a
/// v48 server emits.
///
/// **v50 adds the person flag to a tab row.** A popup is now a person's
/// window - a host tab no session's calls drive - and the row says so. The
/// bytes are additive, but the meaning is not: a v49 client would read that
/// row as a session's tab and draw a window as an agent page, so the number
/// moves. `baselines/socket/50/` is the record a v50 server emits.
///
/// **v49 scopes the board to one project** (#3384). `Subject::Board` was a
/// unit variant and its snapshot carried every project's detail; the
/// subscription now names one project (`{"board": {"org": .., "name": ..}}`)
/// and the snapshot's `projects` list carries exactly that one entry. The
/// attention block loses its `agents` count and rotating `sample` of unasked
/// agent actions - computing them walked the held seats of every project
/// whenever a copy's content moved, up to ~63 s on the live fleet - and keeps
/// `last_look`, `checked_at` and `delta`. A project entry gains `rows_total`, the live
/// row count before the read's 100-row bound (Waiting first, then
/// InProgress; the client's header total reads it). A v48 client's `board`
/// subscribe is refused, because its frame no longer decodes and the page
/// draws the refusal; the numbers move because the subscription shape did.
/// `baselines/socket/49/` is the record a v49 server emits.
///
/// **v51 removes the terminal's inferred input state and hand-off secret.**
/// `TerminalState` loses `input_expected` (the password/confirm/prompt
/// inference forge guessed from termios and screen shape) and
/// `TerminalHandOff` loses `secret`; the agent reads the terminal screen
/// itself when deciding to hand off. A v50 client ignores the missing fields,
/// and a v51 client's narrowed decoder ignores them from a v50 server; the
/// shape change moves the number. `baselines/socket/51/` is the record a v51
/// server emits.
///
/// **v52 pushes a turn's settled rows as a delta.** A `TurnComplete` or
/// `TurnCancelled` update to a session subscriber is followed by
/// `ServerMessage::SettledTurns { slot, turns, seq, reread }` when that turn
/// end settled at least one rendered turn from a current held conversation,
/// carrying the rows added since the previous turn end; a turn end with
/// nothing new, a stale epoch, an unsubscribed seat or a turn-end frame with
/// no seat sequence number sends no delta. `seq` is the seat sequence number
/// of the turn-end update the frame follows, and `reread` is `false` on a
/// delta. `reread: true` with `turns` empty is the explicit re-read cue that
/// is the exception: the server could not build the turn end's settled rows
/// for a subscribed seat whose turn-end frame carried `seq` (it holds no
/// current conversation for the seat, the rows added since the previous turn
/// end were lost, the occupant moved, or the build failed, timed out or
/// panicked); an occupant move met when catch-up fails is treated as a stale
/// epoch and sends no cue. The client answers it with exactly one newest-page
/// `more` (the whole re-read allowed when the server says the client lost
/// data). The delta replaces
/// the newest-page pull (`more` with no cursor) a client used to make on
/// every turn end; `more` remains for history paging and the newest-page
/// reads that recover or repair the column: the reconnect's missed read, a
/// deferred ask for a hidden seat, a snapshot that carried no page or a
/// refused subscribe or a seatless refusal's ask, a trim or cut re-fetch, a
/// refused page's retry, and a drawn-seat occupant swap's page ask. A
/// subscribe snapshot may cross before a frame for the same turn end, and
/// clients must not wait for one. A v51 client ignores the new frame and
/// still pulls its page (the desktop client ignores the unknown frame - the
/// shell forwards it and the page's receive returns on an unknown kind - and
/// the web transport logs it as an unknown frame and draws nothing); a v52
/// client reading a v51 server simply shows the live frames without a
/// settle. `baselines/socket/52/` is the record a v52 server emits.
///
/// **v53 bounds the home project and narrows its patch.** `projects[].project`
/// on the home wire loses the unbounded catalog `sessions` list and gains
/// `last_activity` (the newest catalog session's `last_activity`: the
/// transcript's last-modified instant the catalog scan records, or null when
/// the project has none) - the home client only ever read the newest
/// `last_activity` from that list. A home project `set` entry now carries
/// only the fields of `ProjectWire` that moved, with absent meaning unchanged
/// and a present null clearing `chip`, so a flip of the account pool's
/// cooldown/cooling state stops re-sending that entry whole and crosses only
/// its moved fields. A v52 client rejects the missing
/// `sessions` array and draws its failed home beside the skew warning; a v53
/// client rejects a v52 project that states no `last_activity` the same way.
/// `baselines/socket/53/` is the record a v53 server emits.
///
/// **v54 holds a vault batch for the reader.** `vault_batch_ask_pending`
/// carries a `VaultBatchDraft` (the headline, the ordered actions and the
/// live lock stamp) and the `pending_asks` record gains the `vault_batch`
/// ask kind. A v53 client's `askFrom` returns null for an unknown kind, so
/// it would draw no card and the agent's batch would wait on a dock nobody
/// draws; the two halves move together. `baselines/socket/54/` is the record
/// a v54 server emits.
///
/// **v55 makes the seat diff a review-read field.** A seat snapshot's `diff`
/// is `null` unless the read is the review page's own (`review: true`), and
/// seat patches no longer carry `diff`; a review thread row carries `excerpt`,
/// up to five hunk lines around a placed anchor, which is the window the
/// chat's review segment draws before falling back to the captured context.
/// A v54 client reading a v55 server's ordinary record with `diff: null` draws
/// its layers as unknown and its chat excerpt falls back to the captured
/// context; the review page's own review-scoped read still answers, beside
/// the skew warning. `baselines/socket/55/` is the record a v55 server emits.
///
/// **v56 is explicit ask identity.** `subscribe` and `seat_range` carry a
/// client-minted `ask` id: unique among the asks the client mints and
/// strictly increasing. A fresh connection starts at 1 and keeps one counter
/// across its automatic redials. The server treats the id opaquely and echoes
/// it: the `snapshot` and `seat_frames` answers carry it, and an `error`
/// echoes it (`ask`) for a subscribe or `seat_range` refusal - beside the
/// `epoch` a `seat_range` ask named. A v55 or older client carries no `ask`
/// and no longer decodes; it is answered as a `client_message` refusal and
/// the skew notice names the halves. `baselines/socket/56/` is the record a
/// v56 server emits.
///
/// **v57 marks a pushed whole record and adds call-output watches.** A
/// `snapshot` carries exactly one of `ask` and `push`: `ask` answers a
/// `subscribe` as before, and `push` (`session` or `replacement`) marks a
/// whole record the server pushed on a live subscription - a sessionless
/// seat's session coming up, or a numbered `connected`/`session_replaced`
/// frame crossing a watched seat. A v56 client does not know `push` and does
/// not adopt a pushed record; the two halves move together. A client gains
/// the `call_output_watch` frame for a running call's tail, and the server
/// pushes `call_output` updates while it is watched. `baselines/socket/57/`
/// is a composed record: the v56 record plus the v57-only surface, since v58
/// landed before any v57 binary shipped.
///
/// **v58 makes a dependency wait's blockers a set and derives blocks.**
/// `waiting.on` is a JSON array of task ids on board snapshots, archived
/// snapshots, `tasks_changed` frames and tool JSON (one-element for a single
/// blocker), and a board row gains `blocks`: the ids of the live rows waiting
/// on it directly, sorted, empty when none. The shape change moves the number;
/// `baselines/socket/58/` is the record a v58 server emits.
///
/// **v59 combines v57 and v58 on one wire.** A server at v59 speaks both
/// v57's pushed whole records and call-output watches and v58's multi-blocker
/// waits and derived blocks; the two moved in parallel and share no shape.
/// `baselines/socket/59/` is the record a v59 server emits.
///
/// **v60 removes the Extensions surface.** The `extensions` subject, the
/// six plugin and marketplace commands (`plugin_install`, `plugin_update`,
/// `plugin_update_all`, `plugin_check_updates`, `marketplace_add`,
/// `marketplace_repair`) and the five `Plugins*` updates are gone, with
/// their server, workspace, primitive and on-disk plugin host code. A
/// v59 client gets the existing skew notice and, on use, the server's
/// existing unknown-client-message or dispatch refusal. Nothing a client
/// reads in the home snapshot changes shape. `baselines/socket/60/` is
/// the record a v60 server emits.
///
/// **v61 adds the HTML and SVG document kinds and the hybrid HTML anchor.**
/// A `document_read` answer's `document_kind` carries `"html"` or `"svg"`
/// for the two kinds the viewer now renders sanitized in a Shadow DOM host
/// with comments on anchored elements, and a review thread's anchor gains
/// an additive `html` object (absent on code, tree and Markdown document
/// threads) carrying the author key, quote, prefix, suffix, occurrence,
/// label and display path. An HTML or SVG read's threads cross with
/// `resolution: null`: the client viewer places them against its rendered
/// DOM. `baselines/socket/61/` is the record a v61 server emits.
///
/// **v62 removes the CLI version view.** The home snapshot's `cli_version`
/// field and the unit `SessionUpdate` `cli_version_changed` are gone, with
/// the core's local `claude --version` and npm `latest` probes and the two
/// readouts they fed (the home header's `claude` build pair and the session
/// rail footer's CLI version line). A v61 client reading the v62 snapshot
/// draws neither (an absent field reads as no version), and a v62 client
/// hearing a v61 server's `cli_version_changed` treats it as an unknown
/// update under the existing skew notice. `baselines/socket/62/` is the
/// record a v62 server emits.
///
/// **v63 adds `reason` to the document hand-off ask.** A v62 client ignores
/// the field and draws the card exactly as before; a v63 client against a
/// v62 server reads no reason and draws no reason row, the old behaviour. The
/// field is additive, but `document_hand_off_pending` is a sampled shape in
/// the recorded socket contract, so the record moves to 63 rather than
/// editing the v62 record in place. `baselines/socket/63/` is the record a
/// v63 server emits.
///
/// **v64 removes the client-driven model lifecycle.** The models read is a
/// status view only: `dictate_models` carries `enabled`, `models_dir`,
/// `in_use` (each row without `at`) and `speaking` (`enabled`, `models_dir`,
/// `voices`, `voice`), and `dictate_models_changed` patches carry the same
/// four fields. The `check`, `updates`, `rows`, `install`, `activate`,
/// `installed`, `bench`, `results`, `speaking_bench`, `speaking_results` and
/// `read_aloud` fields, the thirteen lifecycle commands
/// (`dictate_catalogue_check`, `dictate_install`, `dictate_activate`,
/// `dictate_deactivate`, `dictate_uninstall`, `dictate_bench`,
/// `dictate_bench_stop`, `dictate_bench_delete`, `voice_bench_start`,
/// `voice_bench_stop`, `dictate_read_aloud_start`,
/// `dictate_read_aloud_stop`, `dictate_read_aloud_delete`) are gone, and
/// `in_use[].from` carries the config key
/// (`[dictate]`/`[tts]`) and the model variant the key names, or the
/// compiled default (the compiled pin) - the runtime-pick value
/// (`from: "installed"` with its `variant`) is gone alongside `at`. A v63
/// client reading the v64 record fails on the removed required `installed`
/// field, the installed-model list: its `modelsFrom`
/// (`client/src/wire/models.ts`) defaults every removed top-level field
/// except `installed`, so the v1.2.40 client's `benchTargets` and
/// `roleModels` (`client/src/models/view.ts`) throw a `TypeError` on the
/// absent list (V8 words it `installed is not iterable`) when the Models
/// page or the dictation panel reads the record. Its lifecycle command
/// frames are refused as `dispatch` errors, whose refusal names the
/// restart. A new client defaults every field its `modelsFrom` reader takes -
/// the v64 reader reads only `enabled`, `models_dir`, `speaking` and
/// `in_use`, and ignores the removed fields - so a server at a skew in
/// either direction never makes it throw; the shipped v1.2.40 client cannot
/// be changed retroactively.
/// `baselines/socket/64/` is the record a v64 server emits.
///
/// **v65 routes subagent frames to a dispatch store and serves them on
/// demand.** A chat page, snapshot, settled delta and seat update stream now
/// carry main-thread frames only: a `ChatAppended` whose frame names a
/// dispatch parent crosses a seat subscriber as the numbered
/// `dispatch_elided` placeholder (same seq and span, no content), while the
/// ring, the seat copy's watermark and a rebuilt copy's cover advance past
/// it. The real frame feeds a per-seat, per-dispatch store charged in the
/// conversation budget and evicted with the seat copy; an expanded agent row
/// reads it with the new `dispatch {conversation, dispatch, before, turns}`
/// message, answered by `dispatch_page {conversation, dispatch, messages,
/// cursor, state}` (state `frames`, `empty` or `unavailable`) and pages
/// older frames through a `u:<uuid>` cursor, falling back to the dispatch's
/// sidecar on a cold seat. `watch_dispatch {conversation, dispatch, watch}`
/// starts or stops a connection's live watch (set semantics, at most 32),
/// and a watched dispatch's new frames - its parented frames and its own
/// task lifecycle frames - arrive as
/// `dispatch_frame {conversation, dispatch, msg}`. A cold chat read (the
/// cold-seat seed) carries the session's own rows only. A resume folds the
/// sidecars so the agent cards seed, and the workspace strips the parented
/// frames from the history it hands on, so the `Connected` history and the
/// chat copy stay main-only. `baselines/socket/65/` is the record a v65
/// server emits.
///
/// **v65 restores the vault biometric enrolment and revoke commands.** The
/// app-level `biometric_enrol`, `biometric_revoke`, `vault_enrolment_material`
/// and `vault_unlock` commands are back, and the home read carries `biometric`
/// (the enrolment list) and `vault` (the shared session's lock state and idle
/// bound) again. A v64 server refuses the four commands as unknown, and a v64
/// client reading the v65 snapshot draws neither field. The two updates
/// `biometric_enrolments_changed` and `vault_lock_changed` move those home
/// fields again, so a home subscriber is sent the patch when either moves.
/// `baselines/socket/65/` is the record a v65 server emits.
///
/// **v66 changes two shapes: the agent row drops `has_background_work`, and
/// the settings write ask marks a removed account entry.** The home
/// snapshot's `agents[]` rows no longer carry the field: the lifecycle now
/// reports `Running` for a working seat that is not blocked on a person (a
/// chat turn in flight, a prompt queued for the CLI, or background work the
/// CLI last reported), with `Attention` still outranking it while a pending
/// ask is held, and the client no longer promotes background work over the
/// lifecycle. A v65 client reading a v66 row sees no field (its promotion
/// reads it as false) and draws the server's `Running`; a v66 client against
/// a v65 server draws the lifecycle the v65 server states, and the protocol
/// skew notice names the mismatch. `SettingsWriteChange` gains
/// `removed: bool` (false on every set or clear row): a `settings__unset`
/// of a declared account's whole `accounts.<display_name>` entry sends
/// `removed: true` with `unset: true` and `proposed: null`, so the dock
/// draws that row removed from the configuration rather than cleared to its
/// default. A v65 client ignores the field and draws the entry row as
/// cleared; a v66 client reading a v65 server never sees a removed row. The
/// additive `removed` field bumps the number because `SettingsWritePending`
/// is a sampled shape in the recorded contract, so the record moves with
/// it, and a v65 client would draw a removal as a cleared leaf, which
/// misnames the action. `baselines/socket/66/` is the record a v66 server
/// emits.
///
/// **v67 removes `mcp_families` from a thread spawn command and its
/// thread-spawn reply.** Families are host-native tools declared to the
/// engine, so a thread gets the whole catalogue and there is no family
/// selection to send or echo. A v66 client's `mcp_families` field is
/// ignored, and a v67 client reads the reply without expecting the field.
/// `baselines/socket/67/` is the record a v67 server emits.
///
/// **Additive fields do not bump.** `diff.base_error` is one, carried on the
/// v16-era record: a client older than the field draws the vaguer line it
/// always drew, and nothing it sends changes.
pub const PROTOCOL_VERSION: u32 = 67;

/// The socket's keepalive: how often a connection is asked to prove it is
/// still there, how long it may stay silent before it is reaped, and how long
/// it may go without a completed write before a watchdog outside its future
/// ends it.
///
/// **The socket carried none**, so a peer that vanished without closing - a
/// slept machine, a wedged process, a network that went away - left its
/// viewer attached and any companion waiting, with neither side told the
/// other was gone. A test shortens the set rather than waiting the shipping
/// one out.
///
/// **The wedge bound is the task's, not the peer's.** A beat in the
/// connection's own `select!` cannot fire while the connection is parked in
/// an await, so `dead` covers a silent peer only while the loop still runs;
/// `wedge` covers a loop that stopped running, and it counts completed writes
/// rather than loop turns because one turn can issue several writes.
#[derive(Clone, Copy, Debug)]
pub struct Heartbeat {
    pub every: Duration,
    pub dead: Duration,
    pub wedge: Duration,
}

impl Default for Heartbeat {
    fn default() -> Self {
        Self {
            every: connection::HEARTBEAT_EVERY,
            dead: connection::HEARTBEAT_DEAD,
            wedge: connection::WEDGE_DEAD,
        }
    }
}

/// The longest one frame may take to reach the socket before its peer is
/// judged to have stopped reading.
///
/// **A write had no bound**: a peer that vanished with a frame in flight
/// leaves no ping outstanding, so the keepalive cannot see it, and TCP can
/// take minutes to report the socket gone (#2473). The floor is the slowest
/// frame measured - a 3.5 MB snapshot to a slow client, 31.6 s - and 60 s
/// clears it by close to double and is the keepalive's own dead bound, so the
/// two mechanisms measure a dead peer on the same scale.
pub(crate) const WRITE_BOUND: Duration = Duration::from_secs(60);

/// A frame write that outlived [`WRITE_BOUND`].
///
/// **A partial frame cannot be resumed**: a client still parsing the frame it
/// began would read a resumed stream as garbage, so the connection ends
/// rather than the write being retried.
#[derive(Debug)]
pub(crate) struct WriteStalled {
    pub(crate) bound: Duration,
    /// How long the write had run when the bound cut it, which is the only
    /// timing a stalled write ever gets: it never reaches the writer's own
    /// record.
    pub(crate) waited: Duration,
}

impl std::fmt::Display for WriteStalled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the peer stopped reading: a frame write did not complete within {:?}",
            self.bound
        )
    }
}

impl std::error::Error for WriteStalled {}

/// Wait on one socket write under `bound`, failing as [`WriteStalled`] when it
/// does not complete in time.
async fn write_within<T, F>(bound: Duration, write: F) -> anyhow::Result<T>
where
    F: std::future::Future<Output = anyhow::Result<T>>,
{
    let at = tokio::time::Instant::now();
    match tokio::time::timeout(bound, write).await {
        Ok(answered) => answered,
        Err(_) => Err(anyhow::Error::new(WriteStalled { bound, waited: at.elapsed() })),
    }
}

/// What a connection answers from: the surface it reads and dispatches
/// through, the working-tree cache behind the git read, the conversations
/// the stream has seeded, the shared-file inbox the upload commands answer
/// from, the live state a late subscriber cannot reconstruct for itself,
/// and the `[client]` settings the greeting carries.
///
/// The conversations are here rather than on the surface because they are
/// the TRANSPORT's: they exist so this socket stops reading a whole
/// transcript per client per request, and a view reading the same seat
/// through the surface keeps its own copy in its own session state.
pub struct TransportState {
    pub surface: Arc<ViewSurface>,
    pub work: Arc<WorkCache>,
    pub conversations: Arc<conversation::Conversations>,
    /// The repair-read cache: one seat's last whole transcript read, held so a
    /// catch-up burst of seat-range asks shares one parse.
    pub conversation_reads: Arc<conversation::ConversationReadCache>,
    /// The branch-layer content scans each seat last took, held so an
    /// ordinary seat read reuses its scan while the branch identity holds.
    pub branch_scans: Arc<wire::BranchScanCache>,
    /// The shared-file inbox: an upload's registry and its partial files.
    /// **Every operation on it is blocking I/O**, so a caller runs each on a
    /// blocking thread rather than on the connection's loop. Process-wide
    /// because an upload outlives the connection that began it: a reconnected
    /// client resumes the same entry.
    pub uploads: Arc<upload::Uploads>,
    pub live: Mutex<Live>,
    /// The settings frame, encoded once per document and shared by every
    /// connection. `None` until the first document is published; a
    /// connection that attaches later reads the current one.
    pub settings: tokio::sync::watch::Sender<Option<Arc<str>>>,
    /// The server's browser fleet, when one is installed: the connection
    /// attaches viewers, routes input and takes the controller role through
    /// it. `None` is a transport with no fleet (tests, a platform with no
    /// CEF host), where a viewer's attach answers its refusal.
    pub browser_host: Option<Arc<dyn forge_workspace::browser::BrowserHost>>,
    /// The socket's keepalive: how often a connection is asked to prove it
    /// is there, and how long it may stay silent before it is reaped.
    pub heartbeat: Heartbeat,
}

impl TransportState {
    /// The state a running forge serves its socket from, derived from the
    /// core it is a view of.
    ///
    /// **One place, so the pieces cannot drift apart.** Every field here is
    /// something the socket needs that the workspace owns or that is the
    /// transport's own.
    pub fn for_workspace(workspace: &Arc<forge_workspace::Workspace>) -> Self {
        let documents = workspace.subscribe_settings();
        let initial = documents.borrow().clone().and_then(|document| encode_settings(&document));
        let (settings, _settings_rx) = tokio::sync::watch::channel(initial);
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(publish_settings(documents, settings.clone()));
        }
        let server_config = workspace.server_config();
        let budget_bytes =
            usize::try_from(server_config.conversation_memory_budget_bytes).unwrap_or(usize::MAX);
        // **The evictor handle is always attached**, even at a zero budget:
        // it is how fold-panic recovery sheds a ring (`discard_under_fill`)
        // and how a budget eviction drops one; `evict_over_budget` returns
        // early at `budget_bytes == 0`, so zero still means no total budget.
        let evictor: Option<Arc<dyn forge_workspace::ConversationEvictor>> =
            Some(workspace.conversation_evictor());
        let state = Self {
            surface: Arc::new(ViewSurface::new(Arc::clone(workspace))),
            work: Arc::new(WorkCache::new()),
            conversations: Arc::new(conversation::Conversations::with_budget(
                budget_bytes,
                evictor,
            )),
            conversation_reads: Arc::new(conversation::ConversationReadCache::new(Arc::clone(
                workspace,
            ))),
            uploads: Arc::new(upload::Uploads::new(workspace.app_support_dir())),
            // The process is another viewer of the same seats, so the
            // attachment count has to see it: a turn finishing on a seat this
            // process shows is one the reader watched.
            live: Mutex::new(Live::new()),
            settings,
            browser_host: workspace.browser_host(),
            branch_scans: Arc::new(wire::BranchScanCache::new()),
            heartbeat: Heartbeat::default(),
        };
        // **The inbox's only cleaner.** A dropped upload's partials are
        // removed once its hour is up even when no new upload ever begins, so
        // the registry sweeps on a clock rather than on the next client's
        // arrival. The weak handle lets the task go with the state.
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(sweep_uploads(Arc::downgrade(&state.uploads)));
        }
        state
    }

    /// [`TransportState::for_workspace`] with the keepalive shortened, so a
    /// test can watch a silent peer be reaped without waiting a minute of
    /// real time. Production builds never see it.
    #[cfg(feature = "testing")]
    #[must_use]
    pub fn with_heartbeat(mut self, heartbeat: Heartbeat) -> Self {
        self.heartbeat = heartbeat;
        self
    }
}

/// A settings watch holding no document, for a transport built by hand (a
/// test): a connection with no frame draws its page's waiting state.
#[cfg(any(test, feature = "testing"))]
pub fn settings_channel() -> tokio::sync::watch::Sender<Option<Arc<str>>> {
    tokio::sync::watch::channel(None).0
}

/// Encode one settings document once, so every connection writes the same
/// bytes rather than building the frame for itself.
fn encode_settings(document: &forge_primitives::SettingsDocument) -> Option<Arc<str>> {
    let message = envelope::ServerMessage::Settings { document: document.clone() };
    match serde_json::to_string(&message) {
        Ok(text) => Some(Arc::from(text)),
        Err(error) => {
            tracing::error!(
                target: crate::logging::targets::APP_LIFECYCLE,
                event_name = "settings_unencodable",
                %error,
                "the settings frame could not be encoded; connections draw no settings",
            );
            None
        }
    }
}

/// Follow the workspace's document and hand each new one to every connection
/// through the watch, encoded once.
async fn publish_settings(
    mut documents: tokio::sync::watch::Receiver<Option<Arc<forge_primitives::SettingsDocument>>>,
    settings: tokio::sync::watch::Sender<Option<Arc<str>>>,
) {
    while documents.changed().await.is_ok() {
        let current = documents.borrow_and_update().clone();
        let Some(document) = current else { continue };
        let Some(encoded) = encode_settings(&document) else { continue };
        if settings.borrow().as_deref() != Some(encoded.as_ref()) {
            settings.send_replace(Some(encoded));
        }
    }
}

/// How often the shared-file inbox is swept for uploads past their grace
/// window. Ten minutes against an hour's window: a partial is removed at most
/// ten minutes after it expires, and the sweep costs a lock and a map walk.
const UPLOAD_SWEEP_EVERY: std::time::Duration = std::time::Duration::from_secs(10 * 60);

/// Remove expired uploads on a clock, so an abandoned share's partials do not
/// wait for the next client to arrive.
///
/// The registry's own lock is held across file removal, so the sweep runs on a
/// blocking thread; the task ends with the state it sweeps.
async fn sweep_uploads(uploads: std::sync::Weak<upload::Uploads>) {
    let mut tick = tokio::time::interval(UPLOAD_SWEEP_EVERY);
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    // The first tick is immediate; the grace window has not turned on a
    // registry younger than a second. The orphan scan runs first there, so a
    // restart's partials are removed before any new upload begins.
    tick.tick().await;
    while let Some(uploads) = uploads.upgrade() {
        let _ = tokio::task::spawn_blocking(move || {
            uploads.sweep();
            uploads.sweep_orphans(std::time::SystemTime::now());
        })
        .await;
        tick.tick().await;
    }
}

/// Serve the socket on `listener` until the process ends.
///
/// The listener is the caller's rather than bound here, so a test can bind
/// port 0 and know the address it bound, and so a caller that cannot bind
/// decides for itself whether that is fatal - which is what keeps a busy
/// port from becoming a new way for forge to refuse to start.
///
/// **A failed fold start fails serve loudly.** No healthy-looking socket may
/// come up without a fold: every seat's copy, watermark and mark comes from
/// that stream, so a serve with no fold accepts connections and never
/// updates them.
///
/// **A stopped serve joins the fold thread before returning.** The thread
/// holds a strong `Arc<TransportState>`, which holds the workspace, so
/// dropping the handle and leaving the thread parked would keep the workspace
/// alive for the process's life (#3080/#2936). The `FoldThread` guard's drop
/// signals the thread and joins it, releasing the state before serve's future
/// ends.
pub async fn serve(
    state: Arc<TransportState>,
    listener: TcpListener,
    updates: tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
) -> anyhow::Result<()> {
    // The stream is folded ONCE, here, rather than by each connection: the
    // marks and the composer's state are what the core has said, so they
    // advance whether or not a client is attached - and a connection folding
    // its own copy would both multiply the work by the number of clients and
    // stop the state advancing the moment the last one left.
    //
    // **The subscription arrives from the caller, taken before this task was
    // spawned.** The boot wave runs after `serve_socket` returns, so a seal
    // the first spawned session emits finds the fold already attached; a
    // subscription taken in here would be a race the boot order has no reason
    // to win, and a dropped `Connected` is a seat whose conversation the
    // transport never holds.
    //
    // Observing: the fold renders no prompt, and the boot notice belongs to
    // the view that does.
    //
    // **The fold runs on its own dedicated OS thread**, neither a runtime
    // task nor the shared blocking pool: every apply takes a seat's fold
    // lock, so a saturated pool or a parked worker would stall the fold for
    // every seat, and every frame would pay a task handoff.
    //
    // `_fold` stays alive for the whole of `serve`: its drop signals and
    // joins the thread on return, error, and future cancellation alike.
    let _fold = spawn_fold_thread(Arc::clone(&state), updates)
        .map_err(|err| anyhow::anyhow!("start the stream fold: {err}"))?;

    let router = Router::new().route("/socket", get(connection::upgrade)).with_state(state);
    // Each connection carries the peer it was accepted from: the log names
    // which attached client an open served (#2506).
    axum::serve(listener, router.into_make_service_with_connect_info::<std::net::SocketAddr>())
        .await?;
    Ok(())
}

/// The running stream fold, joined when it goes out of scope.
///
/// **The join is the point.** The fold thread owns a strong
/// `Arc<TransportState>`, which reaches the workspace through the view
/// surface and the read cache; a dropped [`std::thread::JoinHandle`] detaches
/// the thread, which stays parked on the updates channel for the process's
/// life and keeps the workspace alive with it (#3080/#2936). Dropping this
/// guard signals the thread's stop watch and waits for it to exit, so the
/// state is released before the guard's owner returns.
struct FoldThread {
    stop: tokio::sync::watch::Sender<bool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

impl Drop for FoldThread {
    fn drop(&mut self) {
        if let Some(handle) = self.handle.take() {
            let _ = self.stop.send(true);
            let _ = handle.join();
        }
    }
}

/// Start the stream fold on its own dedicated OS thread.
fn spawn_fold_thread(
    state: Arc<TransportState>,
    updates: tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
) -> std::io::Result<FoldThread> {
    let (stop, stop_rx) = tokio::sync::watch::channel(false);
    let handle = std::thread::Builder::new()
        .name("forge-fold".to_owned())
        .spawn(move || fold_the_stream(state, updates, stop_rx))?;
    Ok(FoldThread { stop, handle: Some(handle) })
}

/// A caught panic's payload as text for a log record.
fn panic_message(payload: &(dyn std::any::Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|text| (*text).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "a panic with no message".to_owned())
}

/// A waker that unparks the fold thread, so the thread can block on a future.
struct ThreadWake(std::thread::Thread);

impl std::task::Wake for ThreadWake {
    fn wake(self: Arc<Self>) {
        self.0.unpark();
    }

    fn wake_by_ref(self: &Arc<Self>) {
        self.0.unpark();
    }
}

/// Wait for the next frame on the fold channel, or `None` when the stop
/// signal fires or the channel closes.
///
/// The fold thread is an OS thread rather than a runtime worker, so it blocks
/// here with a minimal `block_on`: poll the select future, park the thread
/// when it is pending, and let [`ThreadWake`] unpark it when either branch is
/// ready. No unsafe.
fn wait_for_frame(
    updates: &mut tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
    stop: &mut tokio::sync::watch::Receiver<bool>,
) -> Option<SeatUpdate> {
    use std::future::Future as _;
    use std::task::{Context, Poll};

    let waker = std::task::Waker::from(Arc::new(ThreadWake(std::thread::current())));
    let mut context = Context::from_waker(&waker);
    let mut future = std::pin::pin!(async {
        tokio::select! {
            biased;
            // `changed()` errors when the sender is dropped, which is also a
            // stop: both branches answer `None`.
            _ = stop.changed() => None,
            frame = updates.recv() => frame,
        }
    });
    loop {
        match future.as_mut().poll(&mut context) {
            Poll::Ready(frame) => return frame,
            Poll::Pending => std::thread::park(),
        }
    }
}

/// Fold the core's stream into the live state and the conversations this
/// transport holds.
///
/// **One fold for the whole socket rather than one per connection**, and it
/// is what seeds a seat: `Connected` arrives here, emitted by the session
/// task in its own order, so a conversation and the frames that follow it
/// have one producer. It attaches at boot, before any session spawns, which
/// is what lets every seat's seal land on a copy.
///
/// **Runs on its own dedicated OS thread**, never a runtime worker and never
/// the shared blocking pool: every apply takes a seat's fold lock, so a
/// blocked worker or a saturated pool would stall the fold for every seat.
/// A panicked frame is caught here: its seat's held copy is discarded and
/// its watermark reset, so the stream continues and the next read rebuilds
/// the copy from the ring or seeds it from the transcript. Letting the panic
/// reach the thread would stop the one fold and strand every seat.
///
/// **The seat's fill lock is taken before the catch and held through the
/// panic handling.** A concurrent fill or transcript seed cannot interleave
/// between the panic and the discard, and because the guard is held in this
/// frame's outer scope rather than touched inside the unwinding closure the
/// mutex is not poisoned by the unwind.
// The fold thread's own Arc to the transport; the loop only borrows it, and
// clippy cannot see the ownership the thread was handed.
#[allow(clippy::needless_pass_by_value)]
fn fold_the_stream(
    state: Arc<TransportState>,
    mut updates: tokio::sync::mpsc::UnboundedReceiver<SeatUpdate>,
    mut stop: tokio::sync::watch::Receiver<bool>,
) {
    let mut probes = probe::ContextProbe::default();
    while let Some(frame) = wait_for_frame(&mut updates, &mut stop) {
        // A test's hold, so an encode's catch-up is driven rather than raced.
        // The stop watch ends the wait too, so a teardown with a hold still
        // armed cannot hang the joining drop.
        #[cfg(any(test, feature = "testing"))]
        while state.conversations.fold_is_held() {
            if *stop.borrow() {
                return;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let seq = frame.seq;
        let kind = frame.update.kind();
        // **One fill at a time per seat.** An encode's catch-up applies from
        // the window when this loop cannot reach in time, and this loop
        // receives those same frames afterwards: the seat's own lock is what
        // makes the watermark check, the apply and the mark one step, so a
        // frame crosses exactly once whichever path got there first. Taken
        // before the catch so the panic handler still holds it.
        let fill = frame.update.slot().map(|slot| state.conversations.fill_lock(slot));
        let _filling = fill
            .as_ref()
            .map(|lock| lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner));
        let folded = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let Some(update) = fold_one_frame(&state, &frame) else {
                return;
            };
            request_context_usage(&state, &mut probes, update);
        }));
        if let Err(payload) = folded {
            let payload = panic_message(payload.as_ref());
            let slot = frame.update.slot();
            let slot_text = slot.map_or_else(|| "<none>".to_owned(), SessionSlot::display);
            if let Some(slot) = slot {
                tracing::error!(
                    event_name = "fold_frame_failed",
                    slot = %slot_text,
                    seq = seq.unwrap_or(0),
                    frame = kind,
                    payload = %payload,
                    "the fold of one frame panicked; the frame's seat copy is discarded and the \
                     stream continues",
                );
                state.conversations.discard_under_fill(slot);
            } else {
                tracing::error!(
                    event_name = "fold_frame_failed",
                    slot = %slot_text,
                    seq = seq.unwrap_or(0),
                    frame = kind,
                    payload = %payload,
                    "the fold of one frame panicked; the frame names no seat, so no copy is \
                     discarded, and the stream continues",
                );
            }
        }
    }
}

/// A test's armed panic for the next frame matching `(slot, seq)`: one-shot,
/// taken when it matches. Drives the fold's panic recovery without a
/// production fault.
#[cfg(any(test, feature = "testing"))]
pub(crate) static PANIC_FOLD: std::sync::Mutex<Option<(SessionSlot, u64)>> =
    std::sync::Mutex::new(None);

/// Arm `PANIC_FOLD` for the frame `(slot, seq)`. Test-only helper for a
/// test outside this module.
#[cfg(any(test, feature = "testing"))]
pub fn arm_fold_panic(slot: SessionSlot, seq: u64) {
    *PANIC_FOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = Some((slot, seq));
}

/// Panic on this frame when a test armed [`PANIC_FOLD`] for it. Test-only.
// The injected unwind is the recovery path under test, so the production ban
// on `panic!` does not apply here.
#[cfg(any(test, feature = "testing"))]
#[allow(clippy::panic)]
fn panic_if_armed(frame: &SeatUpdate) {
    let mut armed = PANIC_FOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let inject = armed
        .as_ref()
        .is_some_and(|(slot, at)| frame.update.slot() == Some(slot) && frame.seq == Some(*at));
    if inject {
        *armed = None;
        drop(armed);
        panic!("injected fold panic");
    }
}

/// Fold one stream frame into the live state and the conversations this
/// transport holds, answering the borrowed update when it landed.
///
/// Runs on the fold thread; split out so [`fold_the_stream`]'s panic
/// containment wraps one frame. **The caller holds the frame's seat fill lock
/// for the whole of `fold_one_frame` and the context ask that follows it**,
/// so the watermark check, the apply and the mark stay one step and the
/// panic handler still owns the lock.
fn fold_one_frame<'a>(state: &TransportState, frame: &'a SeatUpdate) -> Option<&'a SessionUpdate> {
    #[cfg(any(test, feature = "testing"))]
    panic_if_armed(frame);
    let seq = frame.seq;
    let epoch = frame.epoch;
    let update = &frame.update;
    // **A frame an encode has already folded into the copy is not folded
    // again** - except a sealing one. A seal re-mints from 1, so its number
    // can equal the first new frame's, and a watermark that has taken that
    // frame must not take the seal's history away with it: the reseed it
    // carries is the only path the new epoch's rows have into the copy.
    let epoch_frame = matches!(
        &**update,
        crate::SessionUpdate::Connected { .. } | crate::SessionUpdate::SessionReplaced { .. }
    );
    if !epoch_frame
        && let (Some(seq), Some(slot)) = (seq, update.slot())
        && seq <= state.conversations.consumed_for(slot)
    {
        return None;
    }
    crate::live::Live::lock(&state.live).apply(update);
    // **The watermark an answer is measured against.** Marked after the
    // apply, and only where there is a copy to take it: a seat nothing has
    // connected on yet holds no frames, so a number marked there would say
    // a copy has something it has not.
    //
    // **An epoch frame RESETS it instead of marking, before the apply
    // makes the new epoch visible.** That frame is numbered on the run it
    // ends and the next run counts from 1 again, so a watermark left
    // standing would skip the new run's first frames - exactly the numbers
    // it reuses. Clearing it under the fill lock before `apply_at` moves
    // the seat's epoch means no catch-up can see the new epoch beside the
    // previous epoch's watermark.
    if epoch_frame && let Some(slot) = update.slot() {
        state.conversations.consumed(slot, 0);
    }
    state.conversations.apply_at(update, seq, Some(epoch));
    if let Some(slot) = update.slot()
        && !epoch_frame
        && let Some(seq) = seq
        && state.conversations.get(slot).is_some()
    {
        state.conversations.consumed(slot, seq);
    }
    Some(&frame.update)
}

/// Why the socket owes the core a fresh context reading, which is what an
/// update says about a seat's held one.
#[derive(PartialEq, Eq)]
enum Ask {
    /// A turn ended, so the reading is older than the transcript it was taken
    /// from and is asked for again under [`probe`]'s bounds.
    AfterATurn,
    /// A compaction settled, so the reading was taken from a transcript that
    /// no longer exists - wrong rather than merely old, and asked past the
    /// bounds for that reason.
    AfterACompaction,
}

/// Whether this update reports a compaction's own outcome, which is the frame
/// that ends one.
///
/// **The compaction's result field rather than the null status that rides
/// beside it.** The CLI reports a permission-mode change on that same
/// `status`/null shape, and a bare null read as a settle would fire the
/// post-compaction ask - past both bounds - on a mode toggle, mid-compaction,
/// and spend the ask the settle itself is owed.
///
/// A settle with no result field would leave the post-compaction ask unfired
/// and a reading past the token gate unable to be lowered, which is the state
/// this bypass exists to close; the field is on the settle in both pinned
/// captures and a fresh one is where a change to that would show.
///
/// The null half is traded for that, and both directions are disclosed: a result
/// present but null would be read as no settle, and the reading would stand
/// until the next compaction. No captured frame carries it - the corpus has
/// exactly three status shapes, a `compacting` string twice and one settle with
/// a string result - and the null is admitted nowhere else in this predicate.
fn settles_a_compaction(update: &SessionUpdate) -> bool {
    let SessionUpdate::ChatAppended { msg: Message::System { subtype, data, .. }, .. } = update
    else {
        return false;
    };
    subtype == "status" && data.get("compact_result").is_some_and(|result| !result.is_null())
}

/// What this update asks of the core about a seat's context reading.
fn context_ask(update: &SessionUpdate) -> Option<(&SessionSlot, Ask)> {
    let SessionUpdate::ChatAppended { key, msg, .. } = update else {
        return None;
    };
    if settles_a_compaction(update) {
        return Some((key, Ask::AfterACompaction));
    }
    matches!(msg, Message::Result { .. }).then_some((key, Ask::AfterATurn))
}

/// Ask the core for a fresh context reading on a seat a page shows.
///
/// A turn finishing is when a reading stops being true: the transcript grew by
/// the turn, and the number the seat holds was taken before it. A view
/// refreshes on the same frame, for the seat it is addressing, and a client
/// reading a seat is that same act - the answer lands as a
/// [`SessionUpdate::ContextUsageSnapshot`] on the stream that page is already
/// reading.
///
/// Only a seat a page shows, because the reading exists for the reader and the
/// probe costs the CLI a walk over its whole transcript. Bounded by [`probe`],
/// the same limits a view applies to its own ask - except for the
/// post-compaction ask, which may not be refused by the reading it exists to
/// replace.
///
/// Both records below are `debug` lines and nothing else. The refusal is the one
/// asserted, and it is emitted from the spawned fold rather than from anything a
/// test drives - so the test that reads it back holds a subscriber across its
/// awaits rather than calling the crate's `test_support::logged`, which runs a
/// closure to completion on the caller's thread and cannot span the fold. The
/// read path's own ask in `transport::wire` has the same record and no test.
///
/// That refusal is not only the no-agent case: the same arm carries a seat with
/// no stamped session id and one whose session has closed, which is what
/// `refresh_context_usage` refuses.
fn request_context_usage(
    state: &TransportState,
    probes: &mut probe::ContextProbe,
    update: &SessionUpdate,
) {
    let Some((key, why)) = context_ask(update) else {
        return;
    };
    // A page has to be showing the seat for a turn's ask, because that one is
    // speculative: the reading may never be drawn.
    //
    // **A settled compaction is not speculative - it is corrective, and it
    // does not wait for a page.** The reading it invalidates is the core's,
    // and every view reads that one, so a seat nobody is showing keeps a
    // number that is wrong rather than merely old - and a page opened on it
    // afterwards reads that number and is never asked, the read path guarding
    // on a reading being present. Nothing else asks for it either: a turn's
    // ask is refused by the reading the settle has yet to replace.
    if why == Ask::AfterATurn && !Live::lock(&state.live).is_attached(key) {
        return;
    }
    let now = Instant::now();
    match why {
        Ask::AfterATurn => {
            if let Err(declined) = probes.admit(key, || state.surface.header(key).context, now) {
                tracing::debug!(
                    event_name = "context_usage_refresh_skipped",
                    ?declined,
                    slot = %key.display(),
                    "a turn ended on a seat a client shows and its context reading was not asked \
                     for",
                );
                return;
            }
        }
        Ask::AfterACompaction => probes.force(key, now),
    }
    if let Err(error) = state.surface.refresh_context_usage(key) {
        tracing::debug!(
            event_name = "context_usage_request_failed",
            %error,
            slot = %key.display(),
            "a seat a client shows was due a context reading and its probe was not requested",
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    impl TransportState {
        /// A transport built by a test that never exercises the file
        /// commands: an inbox with no app-support dir, where every upload
        /// refuses.
        pub(crate) fn no_uploads() -> Arc<upload::Uploads> {
            Arc::new(upload::Uploads::new(Err("this test has no upload inbox".to_owned())))
        }

        /// A repair-read cache over `workspace` - the transport's own core -
        /// so a hand-built state that does receive a `SeatRange` answers from
        /// the same workspace the fleet seeded.
        pub(crate) fn reads_for(
            workspace: Arc<forge_workspace::Workspace>,
        ) -> Arc<crate::transport::conversation::ConversationReadCache> {
            Arc::new(crate::transport::conversation::ConversationReadCache::new(workspace))
        }
    }

    /// **The book's stated protocol revision is the constant this server
    /// ships.** A shape change bumps `PROTOCOL_VERSION` and moves the book's
    /// greeting example and revision sentence in the same cut; drift fails
    /// here rather than leaving a client author reading the wrong number.
    #[test]
    fn the_book_states_the_shipped_protocol_revision() {
        let book = include_str!("../../../docs/book/src/socket.md");
        assert!(
            book.contains(&format!("\"version\": {PROTOCOL_VERSION},")),
            "the greeting example states the shipped protocol version {PROTOCOL_VERSION}",
        );
        assert!(
            book.contains(&format!("this revision is v{PROTOCOL_VERSION}.")),
            "the revision sentence states the shipped protocol version {PROTOCOL_VERSION}",
        );
        assert!(
            book.contains(&format!("around this v{PROTOCOL_VERSION}")),
            "the skew paragraph states the shipped protocol revision {PROTOCOL_VERSION}",
        );
    }

    /// **The shipping keepalive is the pair the book states.** Those numbers
    /// are what a client author reads, and the dead one is how fast a call on
    /// a paused host fails, so a drift here must fail a test rather than
    /// quietly change both.
    #[test]
    fn the_shipping_heartbeat_is_the_documented_pair() {
        let heartbeat = Heartbeat::default();
        assert_eq!(heartbeat.every, Duration::from_secs(15), "a ping every 15 s");
        assert_eq!(heartbeat.dead, Duration::from_secs(60), "and 60 s without an answer");
        // The book states this bound as four write bounds, and a healthy
        // connection must never be reaped into a redial loop, so the
        // relationship is pinned rather than left to drift with the prose.
        assert_eq!(
            heartbeat.wedge,
            Duration::from_secs(240),
            "and four write bounds before a wedge"
        );
        assert!(
            heartbeat.wedge >= WRITE_BOUND * 4,
            "the wedge bound must clear the longest bounded operation: {:?} against {:?}",
            heartbeat.wedge,
            WRITE_BOUND,
        );
    }

    /// **The shipping write bound is the value the book states.** It is what
    /// the book tells a client author about a peer that stopped reading, so a
    /// drift must fail a test rather than quietly change it - and it must
    /// clear the slowest frame measured (31.6 s) with room.
    ///
    /// The three claims are ordered value, floor, pairing: a run reports the
    /// first that fails and the next run reports the next, which is enough for
    /// a constant this small.
    #[test]
    fn the_shipping_write_bound_is_the_documented_value() {
        assert_eq!(WRITE_BOUND, Duration::from_secs(60), "one frame, 60 s");
        assert!(
            WRITE_BOUND > Duration::from_secs_f64(31.6),
            "the slowest frame measured must not trip the bound: {WRITE_BOUND:?}",
        );
        assert_eq!(
            WRITE_BOUND,
            Heartbeat::default().dead,
            "the book says the two bounds match, so the mechanisms measure a dead peer on one \
             scale",
        );
    }

    /// **The inbox is swept on its own clock, not only when a client
    /// arrives.** The task's first tick is immediate, so a restart's orphaned
    /// partials go before any new upload begins, and the task ends with the
    /// state it sweeps rather than outliving it.
    #[tokio::test]
    async fn the_sweep_task_takes_a_restarts_orphans_at_boot_and_ends_with_the_state() {
        let dir = tempfile::tempdir().expect("a temp dir");
        let project = dir.path().join("inbox").join("Busytools").join("forge");
        std::fs::create_dir_all(&project).expect("the inbox");
        // **The server's own partial name shape**, which is what the sweep
        // keys on: a landed file whose display name ends in `.partial` is
        // never taken.
        let stale = project.join(".forge-upload-7-0.partial");
        std::fs::write(&stale, b"x").expect("this test's own partial");
        let old = std::time::SystemTime::now()
            .checked_sub(upload::GRACE + std::time::Duration::from_secs(1))
            .expect("this test's own clock");
        std::fs::OpenOptions::new()
            .write(true)
            .open(&stale)
            .expect("the stale partial")
            .set_modified(old)
            .expect("this test's own partial");
        let uploads = Arc::new(upload::Uploads::new(Ok(dir.path().to_path_buf())));
        let task = tokio::spawn(sweep_uploads(Arc::downgrade(&uploads)));

        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(10);
        while stale.exists() {
            assert!(tokio::time::Instant::now() < deadline, "the boot sweep never ran");
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        drop(uploads);
        tokio::time::pause();
        tokio::time::advance(UPLOAD_SWEEP_EVERY).await;
        let ended = tokio::time::timeout(std::time::Duration::from_secs(10), task).await;
        assert!(matches!(ended, Ok(Ok(()))), "the task ends with the state");
    }

    /// The words one user message carries, for a test that checks a rebuilt
    /// copy holds a frame's message.
    fn message_text(message: &Message) -> Option<String> {
        let Message::User { message, .. } = message else {
            return None;
        };
        message.content.iter().find_map(|block| match block {
            forge_primitives::ContentBlock::Text { text, .. } => Some(text.clone()),
            _ => None,
        })
    }

    /// A chat frame for `slot` carrying one user message with `text`.
    fn chat_update(slot: &SessionSlot, uuid: &str, text: &str) -> SessionUpdate {
        let msg: Message = serde_json::from_value(serde_json::json!({
            "type": "user", "uuid": uuid, "session_id": "s",
            "message": {"role": "user", "content": text},
        }))
        .expect("a chat frame");
        SessionUpdate::ChatAppended { key: slot.clone(), msg, source: None }
    }

    /// **The stream fold's applies take no seat lock on a runtime worker.**
    ///
    /// `fold_the_stream` is one fold over every seat's stream, and each apply
    /// takes the seat's fold lock; on a runtime worker a fold parked there
    /// strands every seat (#3398 path 1). The fold runs on its own dedicated
    /// thread (`forge-fold`), never a runtime worker, and a test-only probe
    /// records where its apply landed. The runtime is pinned to one thread,
    /// so the sampled `worker` is the runtime's only one; the fold's fill
    /// lock and `Live::apply` execute on the same dedicated thread inside
    /// `fold_one_frame`.
    #[tokio::test(flavor = "current_thread")]
    async fn the_stream_fold_locks_no_seat_on_a_runtime_worker() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state.conversations.insert(&seat, crate::transport::conversation::Conversation::empty());
        let updates = fleet.workspace().subscribe_mirror();
        let _folding =
            spawn_fold_thread(Arc::clone(&state), updates).expect("the fold thread starts");
        let worker = std::thread::current().id();
        let probe = crate::transport::conversation::lock_probe::arm();
        fleet.emit(chat_update(&seat, "u-fold", "fold me"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while state.conversations.consumed_for(&seat) < 1 {
            assert!(tokio::time::Instant::now() < deadline, "the fold applied the frame");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let locks = crate::transport::conversation::lock_probe::take(&probe);
        let held = state.conversations.get(&seat).expect("the seat is held");
        let covered = std::ptr::from_ref(Arc::as_ref(&held)).addr();
        let recorded: Vec<std::thread::ThreadId> = locks
            .iter()
            .filter(|(seat_ptr, _)| *seat_ptr == covered)
            .map(|(_, thread)| *thread)
            .collect();
        assert!(!recorded.is_empty(), "the fold applied the frame through the seat's lock");
        assert!(
            recorded.iter().all(|thread| *thread != worker),
            "the seat's lock was taken on the dedicated fold thread, never the runtime worker: \
             {recorded:?}",
        );
    }

    /// **The served socket folds on its own named thread.** A test's own
    /// [`spawn_fold_thread`] is not the boot path: this drives [`serve`] on a
    /// pinned one-thread runtime, emits a frame on the socket's own stream,
    /// and reads the lock probe for the seat's apply. The apply must land on
    /// the dedicated `forge-fold` OS thread - never the runtime worker - and
    /// aborting the serve task must join the fold so the thread releases its
    /// `Arc<TransportState>`.
    #[tokio::test(flavor = "current_thread")]
    async fn the_served_socket_folds_on_its_own_named_thread() {
        let fleet =
            crate::testing::Fleet::new(&[("TestOrg", &["proj"])]).expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat = SessionSlot::orchestrator("TestOrg", "proj");
        state.conversations.insert(&seat, crate::transport::conversation::Conversation::empty());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let updates = fleet.workspace().subscribe_mirror();
        let served = tokio::spawn(crate::transport::serve(Arc::clone(&state), listener, updates));
        let worker = std::thread::current().id();
        let probe = crate::transport::conversation::lock_probe::arm();
        fleet.emit(chat_update(&seat, "u-served", "fold me"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while state.conversations.consumed_for(&seat) < 1 {
            assert!(
                tokio::time::Instant::now() < deadline,
                "the served socket's fold applied the frame",
            );
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let locks = crate::transport::conversation::lock_probe::take_named(&probe);
        let held = state.conversations.get(&seat).expect("the seat is held");
        let covered = std::ptr::from_ref(Arc::as_ref(&held)).addr();
        let recorded: Vec<(std::thread::ThreadId, Option<String>)> = locks
            .iter()
            .filter(|(seat_ptr, _, _)| *seat_ptr == covered)
            .map(|(_, thread, name)| (*thread, name.clone()))
            .collect();
        assert!(
            !recorded.is_empty(),
            "the served socket's fold applied the frame through the seat's lock",
        );
        assert!(
            recorded.iter().all(|(thread, _)| *thread != worker),
            "the served socket's fold never took the seat's lock on the runtime worker: \
             {recorded:?}",
        );
        assert!(
            recorded.iter().all(|(_, name)| name.as_deref() == Some("forge-fold")),
            "and every apply ran on the dedicated forge-fold thread: {recorded:?}",
        );
        served.abort();
        let _ = served.await;
    }

    /// **A panicked frame discards its seat's copy and the fold continues.**
    ///
    /// The fold runs on one dedicated thread for every seat, so a panic that
    /// reached it would stop every stream; and a frame marked consumed by a
    /// later frame would skip the failed one. The panic is caught while the
    /// fold still holds the frame's seat fill lock, the seat's copy is
    /// discarded with its watermark reset under that lock, the other seat
    /// still folds, and the next read rebuilds the panicked seat from its
    /// ring.
    #[tokio::test]
    async fn the_fold_survives_a_panicked_frame_and_recovers_the_seat() {
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["proj", "other"])])
            .expect("the fleet builds");
        fleet.start("TestOrg", "proj").expect("a live orchestrator session");
        fleet.start("TestOrg", "other").expect("a live orchestrator session");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat_a = SessionSlot::orchestrator("TestOrg", "proj");
        let seat_b = SessionSlot::orchestrator("TestOrg", "other");
        state.conversations.insert(&seat_a, crate::transport::conversation::Conversation::empty());
        state.conversations.insert(&seat_b, crate::transport::conversation::Conversation::empty());
        let updates = fleet.workspace().subscribe_mirror();
        let _folding =
            spawn_fold_thread(Arc::clone(&state), updates).expect("the fold thread starts");
        *PANIC_FOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((seat_a.clone(), 1));
        fleet.emit(chat_update(&seat_a, "u-panic", "before the panic"));
        fleet.emit(chat_update(&seat_b, "u-other", "another seat"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while state.conversations.consumed_for(&seat_b) < 1 {
            assert!(tokio::time::Instant::now() < deadline, "the fold continued after the panic");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            state.conversations.get(&seat_a).is_none(),
            "the panicked seat's copy is discarded"
        );
        assert!(state.conversations.was_evicted(&seat_a), "and the seat is marked for a rebuild");
        assert_eq!(state.conversations.consumed_for(&seat_a), 0, "with its watermark reset");

        crate::transport::wire::encode_subject(
            &state,
            &crate::transport::envelope::Subject::Session(seat_a.clone()),
        )
        .await
        .expect("the seat's record rebuilds its copy from the window");
        let held = state.conversations.get(&seat_a).expect("the seat holds a copy again");
        let texts: Vec<String> = held.lock().messages().iter().filter_map(message_text).collect();
        assert_eq!(
            texts,
            vec!["before the panic".to_owned()],
            "the rebuilt copy carries the frame the fold panicked on",
        );
    }

    /// **A panicked epoch frame resets the watermark too.**
    ///
    /// An epoch frame (`Connected`) resets the seat's watermark rather than
    /// marking it; a panic before that reset would leave the old epoch's
    /// number standing and skip the new epoch's first frames. The panic is
    /// caught while the fold still holds the frame's seat fill lock, the
    /// discard resets the watermark under that lock, and the fold continues
    /// on the next seat's frame.
    #[tokio::test]
    async fn the_fold_survives_a_panicked_epoch_frame() {
        let fleet = crate::testing::Fleet::new(&[("TestOrg", &["epoch", "epoch_other"])])
            .expect("the fleet builds");
        let state = Arc::new(TransportState::for_workspace(&fleet.workspace()));
        let seat_a = SessionSlot::orchestrator("TestOrg", "epoch");
        let seat_b = SessionSlot::orchestrator("TestOrg", "epoch_other");
        state.conversations.insert(&seat_a, crate::transport::conversation::Conversation::empty());
        state.conversations.insert(&seat_b, crate::transport::conversation::Conversation::empty());
        let updates = fleet.workspace().subscribe_mirror();
        let _folding =
            spawn_fold_thread(Arc::clone(&state), updates).expect("the fold thread starts");
        // One ordinary frame first, so the old epoch's watermark stands at 1.
        fleet.emit(chat_update(&seat_a, "u-before", "old epoch"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while state.conversations.consumed_for(&seat_a) < 1 {
            assert!(tokio::time::Instant::now() < deadline, "the fold applied the first frame");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        // The epoch frame is numbered 2 on the run it ends, then panics.
        *PANIC_FOLD.lock().unwrap_or_else(std::sync::PoisonError::into_inner) =
            Some((seat_a.clone(), 2));
        fleet.emit(SessionUpdate::Connected {
            key: seat_a.clone(),
            session_id: forge_primitives::SessionId::from("5b1c2d3e-4f50-4a61-b728-9c0d1e2f3a45"),
            cwd: "/tmp".to_owned(),
            current_model: forge_primitives::runtime::CurrentModel {
                requested_id: None,
                resolved_id: "claude-opus-5".to_owned(),
                display_name_short: "Opus".to_owned(),
                display_name_long: "Opus 5".to_owned(),
                catalog_id: None,
                supports_effort: false,
                supported_effort_levels: Vec::new(),
                supports_auto_mode: None,
                supports_adaptive_thinking: None,
                is_authoritative: false,
            },
            available_models: Vec::new(),
            mode: None,
            history: Vec::new(),
            dropped: 0,
            compaction_count: 0,
        });
        fleet.emit(chat_update(&seat_b, "u-other", "another seat"));
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while state.conversations.consumed_for(&seat_b) < 1 {
            assert!(tokio::time::Instant::now() < deadline, "the fold continued after the panic");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert!(
            state.conversations.get(&seat_a).is_none(),
            "the panicked seat's copy is discarded"
        );
        assert!(state.conversations.was_evicted(&seat_a), "and the seat is marked for a rebuild");
        assert_eq!(
            state.conversations.consumed_for(&seat_a),
            0,
            "the old epoch's watermark is reset, not left to skip the new epoch",
        );
    }
}
