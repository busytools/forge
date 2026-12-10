//! How a fired prompt's row finds the schedule it came from.
//!
//! **The one pairing both paths read.** The dispatch writes the schedule
//! under the prompt's own id; the live row attaches it as its `cron` block,
//! and a row replayed from a transcript afterwards is given the same block
//! from the same record on the read path - so a row drawn either way says
//! which schedule fired it (rule 25's read/live symmetry).
//!
//! Pure row logic: which id a row names its prompt by, and where the block
//! goes. The durable record stays in the host's store, behind `CronStore`.

use std::collections::BTreeMap;

use forge_primitives::cron::CronName;
use forge_primitives::{ContentBlock, Message};

/// The prompt id a user row names, for the pairing's lookup.
///
/// **The block's own id outranks the row's.** A prompt the CLI pressed into
/// a running turn is persisted as an `attachment` row under an id the CLI
/// minted, with the prompt forge sent kept in the `queued_command` block's
/// `source_uuid` - the same rule a view keys its rows by. Every other row
/// carries the prompt's own id as its uuid. A row with neither names no
/// prompt.
pub(crate) fn row_prompt_id(message: &Message) -> Option<&str> {
    let Message::User { message: envelope, uuid, .. } = message else {
        return None;
    };
    let carried = envelope.content.iter().find_map(|block| match block {
        ContentBlock::QueuedCommand { source_uuid: Some(id), .. } if !id.is_empty() => {
            Some(id.as_str())
        }
        _ => None,
    });
    carried.or_else(|| uuid.as_deref().filter(|id| !id.is_empty()))
}

/// Attach each fired prompt's block to the user row that prompt drew.
///
/// **The read half of the row's own block.** A transcript records a fired
/// prompt as its raw prose, so the row replayed from it cannot say which
/// schedule produced the words. The dispatch wrote that pairing under the
/// prompt's own id, which is the id the row names (see `row_prompt_id`), so
/// a read that serves the row puts the block back on it here - and the live
/// frame carries the same field, filled from the same record. An id `names`
/// does not carry leaves its row untouched, and only a user row takes a
/// block: a reply under a prompt's id names no schedule.
pub(crate) fn attach(messages: &mut [Message], names: &BTreeMap<String, CronName>) {
    if names.is_empty() {
        return;
    }
    for message in messages {
        let Some(id) = row_prompt_id(message) else {
            continue;
        };
        let Some(name) = names.get(id) else {
            continue;
        };
        message.set_cron_block(name);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A user prompt row as the read serves it, under `uuid`.
    fn user_row(uuid: Option<&str>, text: &str) -> Message {
        let mut row =
            Message::display_only_user(text.to_owned(), uuid.unwrap_or_default().to_owned());
        if uuid.is_none()
            && let Message::User { uuid: id, .. } = &mut row
        {
            *id = None;
        }
        row
    }

    /// **The read's cron block rides the row its prompt drew, and only that
    /// row.** A fired prompt's transcript row says the raw prose alone, so
    /// the read attaches the pairing the dispatch wrote - keyed by the id the
    /// row carries - for a view to draw the block from (#3001).
    #[test]
    fn a_cron_block_rides_the_user_row_its_prompt_drew() {
        // An assistant frame under the same id: the pairing names a prompt,
        // and a block on a reply would make a model turn claim a schedule.
        let echo: Message = serde_json::from_value(serde_json::json!({
            "type": "assistant",
            "uuid": "forge_prompt_cron_1",
            "session_id": "s",
            "message": { "id": "m-1", "role": "assistant", "model": "m", "content": [] },
        }))
        .expect("an assistant frame");
        let mut messages = vec![
            user_row(Some("forge_prompt_you_1"), "run the checks"),
            user_row(Some("forge_prompt_cron_1"), "summarise overnight CI"),
            echo,
            user_row(None, "the next thing the reader typed"),
            user_row(Some("forge_prompt_you_2"), "a send no schedule produced"),
        ];
        let names = std::collections::BTreeMap::from([(
            "forge_prompt_cron_1".to_owned(),
            CronName { cron_id: "c1".to_owned(), description: Some("Morning summary".to_owned()) },
        )]);

        attach(&mut messages, &names);

        let frames: Vec<serde_json::Value> =
            messages.iter().map(|message| serde_json::to_value(message).expect("encode")).collect();
        assert_eq!(
            frames[1]["cron"],
            serde_json::json!({"cron_id": "c1", "description": "Morning summary"}),
            "the fired prompt's row carries its schedule",
        );
        assert_eq!(
            frames[1]["message"]["content"][0]["text"], "summarise overnight CI",
            "and the prose is the raw prompt the model received",
        );
        for (at, frame) in frames.iter().enumerate().filter(|(at, _)| *at != 1) {
            assert!(
                frame.get("cron").is_none(),
                "row {at} names no fired prompt and draws no block",
            );
        }
    }

    /// A mid-turn carrier as the transcript persists it: an attachment row
    /// hoisted into a user envelope, under the CLI's own row id, with the
    /// prompt forge sent kept in the block's `source_uuid`.
    fn queued_row(uuid: &str, source_uuid: Option<&str>, text: &str) -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "uuid": uuid,
            "session_id": "s",
            "message": {
                "role": "user",
                "content": [{
                    "type": "queued_command",
                    "prompt": text,
                    "commandMode": "prompt",
                    "source_uuid": source_uuid,
                }],
            },
        }))
        .expect("a queued row decodes")
    }

    /// **A queued row names its prompt through `source_uuid`.** The CLI
    /// records a prompt it absorbed into a running turn under an id it
    /// minted, so the row's uuid is not the pairing's key - the block's own
    /// `source_uuid` is. The lookups and the attach must agree on that rule,
    /// or the mid-turn row loses its block on every read after the re-key's
    /// window, on resume and after a restart.
    #[test]
    fn a_queued_row_names_its_prompt_through_source_uuid() {
        let mut messages = vec![
            queued_row("cli-own-id", Some("forge_prompt_cron_9"), "summarise overnight CI"),
            queued_row("forge_prompt_you_3", None, "the reader's own queued words"),
        ];
        let names = std::collections::BTreeMap::from([(
            "forge_prompt_cron_9".to_owned(),
            CronName { cron_id: "c9".to_owned(), description: Some("Morning summary".to_owned()) },
        )]);

        assert_eq!(
            row_prompt_id(&messages[0]),
            Some("forge_prompt_cron_9"),
            "the block's own id outranks the row's",
        );
        assert_eq!(
            row_prompt_id(&messages[1]),
            Some("forge_prompt_you_3"),
            "a row with no source_uuid falls back to its uuid",
        );

        attach(&mut messages, &names);

        let frames: Vec<serde_json::Value> =
            messages.iter().map(|message| serde_json::to_value(message).expect("encode")).collect();
        assert_eq!(
            frames[0]["cron"],
            serde_json::json!({"cron_id": "c9", "description": "Morning summary"}),
            "the absorbed fire's row carries its schedule",
        );
        assert!(frames[1].get("cron").is_none(), "and only that row does");
    }

    /// **A row no pairing answers is served exactly as before.** The control
    /// the property above needs: a non-empty store that knows nothing of
    /// these rows leaves every byte of them alone, so the attach cannot be
    /// what draws a block on an ordinary turn.
    #[test]
    fn a_row_no_pairing_names_is_served_untouched() {
        let mut messages = vec![
            user_row(Some("forge_prompt_you_1"), "run the checks"),
            user_row(Some("forge_prompt_x"), "hello"),
        ];
        let before: Vec<serde_json::Value> =
            messages.iter().map(|message| serde_json::to_value(message).expect("encode")).collect();
        let names = std::collections::BTreeMap::from([(
            "forge_prompt_other".to_owned(),
            CronName { cron_id: "c-other".to_owned(), description: None },
        )]);

        attach(&mut messages, &names);

        let after: Vec<serde_json::Value> =
            messages.iter().map(|message| serde_json::to_value(message).expect("encode")).collect();
        assert_eq!(after, before, "a row with no pairing is unchanged");
    }
}
