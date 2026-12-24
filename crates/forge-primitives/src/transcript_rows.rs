//! Forge's own transcript rows: the delivery record a prompt's read copy is
//! keyed back by, and the display/stamp helpers a view reads off a row.

use serde_json::Value;

use crate::cli::content::ContentBlock;
use crate::cli::messages::{Extras, Message, UserEnvelope};
use crate::cron::CronName;

impl Message {
    /// A user turn forged rather than read off the wire, for prose the model
    /// received and the CLI does not echo back.
    ///
    /// **The id is the prompt's own**, the one its `command_lifecycle` frames
    /// carry: it is what lets a view hold this row while the prompt waits in
    /// the queue, and pair it with the page's later copy of the same message -
    /// which carries the same id, the CLI writing the client's uuid into the
    /// transcript it delivers. Nothing routes on the empty `session_id`.
    pub fn display_only_user(text: String, uuid: String) -> Self {
        Self::display_only_user_with_blocks(text, Vec::new(), uuid)
    }

    /// [`Self::display_only_user`] with the image blocks a prompt's
    /// attachments draw as, placed before the words: the caller builds them
    /// from the attachments it holds, and each carries the payload its row
    /// opens onto as the picture.
    pub fn display_only_user_with_blocks(
        text: String,
        images: Vec<ContentBlock>,
        uuid: String,
    ) -> Self {
        let mut content = images;
        content.push(ContentBlock::Text { text, extras: Extras::new() });
        Message::User {
            message: UserEnvelope { role: "user".to_owned(), content, extras: Extras::new() },
            extras: Extras::new(),
            session_id: String::new(),
            parent_tool_use_id: None,
            uuid: Some(uuid),
            tool_use_result: None,
            timestamp: None,
            synthetic: false,
        }
    }

    /// Attach the cron block a fired prompt's row draws, as the top-level
    /// `cron` field a view reads.
    ///
    /// **One block, one source.** The live row and the read's copy of it both
    /// carry this field, filled from the pairing the dispatch wrote, so a row
    /// says which schedule fired it on either path and a client keeps no
    /// pairing of its own. Applies to a user prompt row; any other frame is
    /// left alone.
    pub fn set_cron_block(&mut self, name: &CronName) {
        let Message::User { extras, .. } = self else {
            return;
        };
        // The store's own value, not a second hand-built copy of its shape:
        // a field the pairing grows reaches the row without a second edit,
        // and the two cannot come to nearly agree. `CronName` is two plain
        // fields, so the encode cannot fail; a frame that somehow refuses it
        // is left without a block rather than with a made-up one.
        if let Ok(block) = serde_json::to_value(name) {
            extras.insert("cron".to_owned(), block);
        }
    }

    /// Attach `stamp` to a frame that carries none.
    ///
    /// **Each kind takes it in the slot the wire's own stamp occupies**, so a
    /// stamped frame reaches a reader shaped exactly like one the CLI stamped
    /// itself: the typed field on [`Message::Assistant`] and [`Message::User`],
    /// the verbatim payload on [`Message::System`] and [`Message::Unknown`],
    /// and the extras every other variant re-emits at the frame's top level -
    /// which is where a wire stamp on those already lands.
    ///
    /// A frame that carries one is left alone: a receipt is a fallback for a
    /// row the CLI did not stamp, never a correction of one it did.
    pub fn stamp_if_absent(&mut self, stamp: &str) {
        match self {
            Message::Assistant { timestamp, .. } | Message::User { timestamp, .. } => {
                if timestamp.is_none() {
                    *timestamp = Some(stamp.to_owned());
                }
            }
            Message::System { data, .. } | Message::Unknown { raw: data, .. } => {
                if let Value::Object(map) = data
                    && !map.contains_key("timestamp")
                {
                    map.insert("timestamp".to_owned(), Value::String(stamp.to_owned()));
                }
            }
            // Listed rather than wildcarded so a new variant fails to compile
            // here until its stamp slot is settled.
            Message::TaskStarted { extras, .. }
            | Message::TaskUpdated { extras, .. }
            | Message::TaskProgress { extras, .. }
            | Message::TaskNotification { extras, .. }
            | Message::ToolProgress { extras, .. }
            | Message::ThinkingTokens { extras, .. }
            | Message::TurnDuration { extras, .. }
            | Message::StopHookSummary { extras, .. }
            | Message::BackgroundTasksChanged { extras, .. }
            | Message::CommandsChanged { extras, .. }
            | Message::HookStarted { extras, .. }
            | Message::HookResponse { extras, .. }
            | Message::HookProgress { extras, .. }
            | Message::Notification { extras, .. }
            | Message::PermissionDenied { extras, .. }
            | Message::CompactBoundary { extras, .. }
            | Message::VcsStateChanged { extras, .. }
            | Message::CodeChangePublished { extras, .. }
            | Message::RateLimitEvent { extras, .. }
            | Message::CommandLifecycle { extras, .. }
            | Message::Result { extras, .. }
            | Message::StreamEvent { extras, .. }
            | Message::Error { extras, .. } => {
                if !extras.contains_key("timestamp") {
                    extras.insert("timestamp".to_owned(), Value::String(stamp.to_owned()));
                }
            }
        }
    }
}

/// A prompt this forge process drew in a seat's conversation.
///
/// **The identity a delivered prompt's read copy comes back without.** The CLI
/// records a prompt it pressed into a running turn as its own user row, under
/// an id it minted, so that row and the display row forge drew for the same
/// prompt share no id. This is the display row's half, kept in the order the
/// prompts started, so the read that serves a transcript can put the delivery
/// id back on the row the CLI recorded under its own.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeliveredPrompt {
    /// The prompt id forge minted, the one its display row and lifecycle
    /// frames were sent under.
    pub uuid: String,
    /// The RAW prompt forge sent, which is what the transcript persists: the
    /// display row's own block is a field beside the frame, never in its text.
    pub text: String,
    /// When the row was drawn, in Unix milliseconds. A record older than the
    /// re-key's window is let go, so an orphan cannot park the queue.
    pub at_ms: u64,
}

/// The delivered prompts one occupant's forge has drawn, and the run they
/// belong to (#3073).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveredLog {
    /// The prompts, oldest first.
    pub prompts: Vec<DeliveredPrompt>,
    /// When this occupant started, in Unix milliseconds: a transcript row
    /// older than this belongs to an earlier run, and the re-key leaves it
    /// alone - a resumed seat's history can say the same words as a new send.
    pub since_ms: u64,
}

/// The fields of a [`DeliveredLog`] that change what a transcript re-key
/// produces, read off the live ring without cloning its prompt bodies.
///
/// **A ring's length and newest stamp alone do not identify its content.**
/// The log keeps a bounded number of the newest records, so a push and a pop
/// in one millisecond leave both the length and the newest `at_ms` unchanged;
/// the newest id rides along to make a stamp a caller can key a cached read
/// by.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DeliveredStamp {
    /// How many records wait, oldest first.
    pub len: usize,
    /// When this occupant started, in Unix milliseconds.
    pub since_ms: u64,
    /// The newest record's own stamp, or 0 when the ring is empty.
    pub last_at_ms: u64,
    /// The newest record's id, empty when the ring is empty.
    pub last_uuid: String,
}

#[cfg(test)]
mod tests_stamp {
    use serde_json::json;

    use super::Message;

    /// The frames a turn runs as, in the shapes the CLI sends and the shapes
    /// a transcript read synthesizes, each with the stamp it must carry once
    /// the fallback has run.
    ///
    /// **One kind per stamp slot**, since the slot is what the rule decides:
    /// the typed field (user, assistant), the verbatim payload (a generic
    /// system subtype) and the extras every typed variant re-emits - the
    /// counter frame a running turn is full of, the hook summary, the
    /// boundary, and the result. The last two entries are the other half of
    /// the rule: a frame that already carries a stamp keeps it whichever slot
    /// the stamp sits in.
    fn kinds() -> Vec<(&'static str, serde_json::Value, &'static str)> {
        vec![
            (
                "user",
                json!({
                    "type": "user",
                    "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]},
                    "session_id": "s1",
                }),
                AT,
            ),
            (
                "assistant",
                json!({
                    "type": "assistant",
                    "uuid": "a1",
                    "timestamp": "2026-10-15T05:18:15.544Z",
                    "session_id": "s1",
                    "message": {
                        "id": "m1",
                        "role": "assistant",
                        "model": "claude-opus-5",
                        "content": [{"type": "text", "text": "working"}],
                    },
                }),
                "2026-10-15T05:18:15.544Z",
            ),
            (
                "system",
                json!({
                    "type": "system",
                    "subtype": "hook_drift_probe",
                    "session_id": "s1",
                    "detail": "an unmodelled subtype",
                }),
                AT,
            ),
            (
                "system the sender stamped",
                json!({
                    "type": "system",
                    "subtype": "hook_drift_probe",
                    "session_id": "s1",
                    "detail": "an unmodelled subtype",
                    "timestamp": "2026-10-15T05:19:00.100Z",
                }),
                "2026-10-15T05:19:00.100Z",
            ),
            (
                "thinking_tokens",
                json!({
                    "type": "system",
                    "subtype": "thinking_tokens",
                    "estimated_tokens": 40,
                    "estimated_tokens_delta": 40,
                    "uuid": "t1",
                    "session_id": "s1",
                    "user_message_uuid": "u1",
                }),
                AT,
            ),
            (
                "stop_hook_summary",
                json!({
                    "type": "system",
                    "subtype": "stop_hook_summary",
                    "hookCount": 1,
                    "hookInfos": [],
                    "hookErrors": [],
                    "hasOutput": false,
                    "level": "suggestion",
                    "preventedContinuation": false,
                    "stopReason": "",
                    "toolUseID": "tu1",
                    "uuid": "h1",
                    "session_id": "s1",
                }),
                AT,
            ),
            (
                "compact_boundary",
                json!({
                    "type": "system",
                    "subtype": "compact_boundary",
                    "uuid": "b1",
                    "session_id": "s1",
                    "compact_metadata": {"trigger": "auto", "pre_tokens": 10, "post_tokens": 2},
                }),
                AT,
            ),
            (
                "result",
                json!({
                    "type": "result",
                    "subtype": "success",
                    "session_id": "s1",
                    "is_error": false,
                    "num_turns": 1,
                    "duration_ms": 12000,
                    "duration_api_ms": 9000,
                }),
                AT,
            ),
            (
                "result the sender stamped",
                json!({
                    "type": "result",
                    "subtype": "success",
                    "session_id": "s1",
                    "is_error": false,
                    "num_turns": 1,
                    "duration_ms": 12000,
                    "duration_api_ms": 9000,
                    "timestamp": "2026-10-15T05:19:40.632Z",
                }),
                "2026-10-15T05:19:40.632Z",
            ),
        ]
    }

    const AT: &str = "2026-10-15T05:18:05.217Z";

    /// **Every kind a turn holds comes off the wire with a stamp a client can
    /// read at the frame's top level** - and a frame that already carries one
    /// keeps it, because a receipt is a fallback and never a correction.
    ///
    /// The client's fold anchors a running turn's clock on the first frame
    /// that carries one, so a kind that cannot hold a stamp is a turn whose
    /// clock starts at the wrong row - or at no row at all.
    #[test]
    fn every_kind_carries_a_stamp_at_the_top_level_it_is_read_from() {
        for (kind, raw, want) in kinds() {
            let mut msg: Message = serde_json::from_value(raw).expect("decode");
            msg.stamp_if_absent(AT);

            let encoded = serde_json::to_value(&msg).expect("encode");
            assert_eq!(
                encoded["timestamp"].as_str(),
                Some(want),
                "{kind} must carry its stamp where a reader finds it",
            );
        }
    }

    /// One frame stamped twice keeps the first stamp: the CLI's own is the
    /// frame's, and forge's receipt only stands in where there is none.
    #[test]
    fn a_second_stamp_never_overwrites_the_first() {
        let mut msg: Message = serde_json::from_value(json!({
            "type": "user",
            "message": {"role": "user", "content": [{"type": "text", "text": "hi"}]},
            "session_id": "s1",
        }))
        .expect("decode");

        msg.stamp_if_absent(AT);
        msg.stamp_if_absent("2026-10-15T06:00:00.000Z");

        let encoded = serde_json::to_value(&msg).expect("encode");
        assert_eq!(
            encoded["timestamp"].as_str(),
            Some(AT),
            "the first stamp is the row's own; a later one does not walk it forward",
        );
    }

    /// The commit and merge frames below are the wire's own
    /// `vcs_state_changed` shapes. **`branch` is absent on merge and
    /// rebase**, as measured on the wire - a fold that required it would
    /// refuse two of the four kinds.
    #[test]
    fn vcs_state_changed_decodes_every_captured_kind() {
        let commit = json!({
            "type": "system",
            "subtype": "vcs_state_changed",
            "kind": "commit",
            "branch": "main",
            "cwd": "/tmp/repo",
            "uuid": "u1",
            "session_id": "s1",
        });
        let msg: Message = serde_json::from_value(commit.clone()).expect("decode");
        let Message::VcsStateChanged { kind, branch, cwd, uuid, session_id, .. } = msg else {
            panic!("expected VcsStateChanged, got {msg:?}");
        };
        assert_eq!(kind, "commit");
        assert_eq!(branch.as_deref(), Some("main"));
        assert_eq!(cwd, "/tmp/repo");
        assert_eq!(uuid, "u1");
        assert_eq!(session_id, "s1");

        let merged = json!({
            "type": "system",
            "subtype": "vcs_state_changed",
            "kind": "merge",
            "cwd": "/tmp/repo",
            "uuid": "u2",
            "session_id": "s1",
        });
        let msg: Message = serde_json::from_value(merged).expect("decode");
        let Message::VcsStateChanged { kind, branch, .. } = msg else {
            panic!("a branchless mutation still reaches the typed variant");
        };
        assert_eq!(kind, "merge");
        assert_eq!(branch, None);
    }

    /// The wire's own `code_change_published` shape.
    #[test]
    fn code_change_published_decodes_the_captured_frame() {
        let raw = json!({
            "type": "system",
            "subtype": "code_change_published",
            "provider": "github",
            "url": "https://github.com/example/example/pull/123",
            "repo": "example/example",
            "identifier": "123",
            "action": "created",
            "branch": "main",
            "uuid": "u1",
            "session_id": "s1",
        });
        let msg: Message = serde_json::from_value(raw.clone()).expect("decode");
        let Message::CodeChangePublished {
            provider, url, repo, identifier, action, branch, ..
        } = &msg
        else {
            panic!("expected CodeChangePublished, got {msg:?}");
        };
        assert_eq!(provider, "github");
        assert_eq!(url, "https://github.com/example/example/pull/123");
        assert_eq!(repo, "example/example");
        assert_eq!(identifier, "123");
        assert_eq!(action.as_deref(), Some("created"));
        assert_eq!(branch.as_deref(), Some("main"));

        // A decode that keeps only what this build reads is a decode that
        // drops CLI data: both frames go back out byte-identical.
        let encoded = serde_json::to_value(&msg).expect("encode");
        assert_eq!(encoded, raw);
    }

    /// The CLI calls both `kind` and `provider` open sets, and `action`
    /// carries verbs this build has no arm for. None of the three may fail a
    /// decode or be replaced by a catch-all marker.
    #[test]
    fn repository_frames_keep_values_this_build_does_not_know() {
        let raw = json!({
            "type": "system",
            "subtype": "vcs_state_changed",
            "kind": "worktree-moved",
            "branch": "topic",
            "cwd": "/tmp/repo",
            "uuid": "u1",
            "session_id": "s1",
        });
        let msg: Message = serde_json::from_value(raw.clone()).expect("decode");
        let Message::VcsStateChanged { kind, .. } = &msg else {
            panic!("expected VcsStateChanged, got {msg:?}");
        };
        assert_eq!(kind, "worktree-moved", "an unknown kind is carried, not refused");
        assert_eq!(serde_json::to_value(&msg).expect("encode"), raw);

        let raw = json!({
            "type": "system",
            "subtype": "code_change_published",
            "provider": "some-new-forge",
            "url": "https://example.test/change/9",
            "repo": "a/b",
            "identifier": "9",
            "action": "auto-merge-enabled",
            "uuid": "u2",
            "session_id": "s1",
        });
        let msg: Message = serde_json::from_value(raw.clone()).expect("decode");
        let Message::CodeChangePublished { provider, action, .. } = &msg else {
            panic!("expected CodeChangePublished, got {msg:?}");
        };
        assert_eq!(provider, "some-new-forge");
        assert_eq!(action.as_deref(), Some("auto-merge-enabled"));
        assert_eq!(serde_json::to_value(&msg).expect("encode"), raw);
    }
}

#[cfg(test)]
mod tests_cron_block {
    use serde_json::json;

    use super::Message;
    use crate::cron::CronName;

    /// **The block is the store's own value, at the frame's top level.** A
    /// view reads `frame.cron` without unwrapping the user envelope, and the
    /// shape is what `CronName` serialises to - so the store's record and the
    /// row's field are one thing, not two that nearly agree.
    #[test]
    fn a_user_row_carries_the_cron_block_the_store_holds() {
        let name =
            CronName { cron_id: "c-7".to_owned(), description: Some("Morning summary".to_owned()) };
        let mut row =
            Message::display_only_user("summarise overnight CI".to_owned(), "p-1".to_owned());
        row.set_cron_block(&name);

        let encoded = serde_json::to_value(&row).expect("encode");
        assert_eq!(
            encoded["cron"],
            serde_json::to_value(&name).expect("the store's shape"),
            "the row carries the store's block verbatim, at the top level",
        );

        // And a decode puts it back where the encode found it.
        let decoded: Message = serde_json::from_value(encoded.clone()).expect("decode");
        assert_eq!(
            serde_json::to_value(&decoded).expect("re-encode"),
            encoded,
            "a row read back off the wire keeps its block",
        );
    }

    /// A schedule registered without a description carries no description
    /// key, exactly as the store writes it: the view falls back to the
    /// prompt rather than to an empty title.
    #[test]
    fn a_bare_schedule_carries_no_description_key() {
        let name = CronName { cron_id: "c-8".to_owned(), description: None };
        let mut row = Message::display_only_user("rotate the logs".to_owned(), "p-2".to_owned());
        row.set_cron_block(&name);

        let encoded = serde_json::to_value(&row).expect("encode");
        assert_eq!(encoded["cron"], json!({"cron_id": "c-8"}));
    }

    /// The block belongs to a user prompt row; any other frame is left as it
    /// was, so a caller that reaches the helper with the wrong frame cannot
    /// invent a field a view would read off a non-row.
    #[test]
    fn another_frame_takes_no_cron_block() {
        let raw = json!({
            "type": "system",
            "subtype": "init",
            "session_id": "s1",
        });
        let mut frame: Message = serde_json::from_value(raw.clone()).expect("decode");
        frame.set_cron_block(&CronName { cron_id: "c-9".to_owned(), description: None });
        assert_eq!(serde_json::to_value(&frame).expect("encode"), raw, "untouched");
    }
}
