//! The user-turn prose one delivered Slack bundle renders into.
//!
//! It carries the ids a reply needs - conversation, each member's own ts, and
//! its thread - because the only way an agent can answer in place is to feed
//! those back to `slack__post` or `slack__edit`.
//! `forge_workspace::envelope::detect_inbound` parses this shape into a Slack
//! envelope and a view renders that as a block, so the bracketed header, its
//! optional age clause, its member count and the one-line-per-member body are
//! a contract with the parser. The family owns both halves: this renderer and
//! the predicates the sweep matches with.
//!
//! Pure by design: no workspace, no clock but the one handed in, so the host
//! calls it with the block's own messages and the subscription's stale age.

use std::fmt::Write as _;
use std::time::{Duration, SystemTime};

use forge_primitives::slack::SlackMessage;

/// The user-turn prose for one conversation's delivered Slack messages.
pub fn to_prose(messages: &[SlackMessage], stale_after: Duration, now: SystemTime) -> String {
    let Some(head) = messages.first() else { return String::new() };
    let newest = messages.iter().map(|message| message.ts.as_str()).max().unwrap_or(&head.ts);
    let mut out = format!(
        "[Slack - workspace '{}', {}] id {} ts {newest}",
        head.workspace, head.conversation_label, head.conversation,
    );
    if let Some(age) = stale_age_clause(newest, stale_after, now) {
        out.push_str(&age);
    }
    if messages.len() > 1 {
        let _ = write!(out, " ({} messages)", messages.len());
    }
    for message in in_thread_order(messages) {
        out.push('\n');
        out.push_str(&member_line(message));
    }
    out
}

const SECONDS_PER_DAY: u64 = 24 * 60 * 60;

/// The `, 8d old` clause a header carries when its newest message is at or
/// past the subscription's stale age. Zero turns the mark off; a future or
/// unparseable ts carries none.
fn stale_age_clause(newest: &str, stale_after: Duration, now: SystemTime) -> Option<String> {
    if stale_after.is_zero() {
        return None;
    }
    let seconds: u64 =
        newest.split_once('.').map_or(newest, |(seconds, _)| seconds).parse().ok()?;
    let now = now.duration_since(SystemTime::UNIX_EPOCH).ok()?.as_secs();
    let age = now.checked_sub(seconds)?;
    if age < stale_after.as_secs() {
        return None;
    }
    Some(if age >= 2 * SECONDS_PER_DAY {
        format!(", {}d old", age / SECONDS_PER_DAY)
    } else {
        format!(", {}h old", age / 3_600)
    })
}

/// The bundle's members in reading order: oldest first, with a thread's
/// replies directly under the parent they answer.
fn in_thread_order(messages: &[SlackMessage]) -> Vec<&SlackMessage> {
    let mut grouped: Vec<(String, &SlackMessage)> = messages
        .iter()
        .map(|message| {
            // A reply whose parent is not in the bundle keeps its place in
            // time: the parent ages out of the sweep window while the
            // thread keeps moving.
            let key = match &message.thread_ts {
                Some(parent) if messages.iter().any(|other| &other.ts == parent) => parent.clone(),
                _ => message.ts.clone(),
            };
            (key, message)
        })
        .collect();
    grouped.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.ts.cmp(&b.1.ts)));
    grouped.into_iter().map(|(_, message)| message).collect()
}

/// Whether a message started a thread: a parent is the message that reports
/// replies and is its own thread root. A root nobody has replied to starts
/// nothing yet, so it reads as a plain root. **The predicate is the same
/// `reply_count > 0 && thread_ts == ts` shape as this crate's `slack.rs`
/// `is_thread_parent`**, read off `latest_reply` here because the primitives'
/// `SlackMessage` carries no `reply_count`; the two are meant to agree.
fn starts_thread(message: &SlackMessage) -> bool {
    message.latest_reply.is_some() && message.thread_ts.as_deref() == Some(message.ts.as_str())
}

/// One bundle member. The `<author>: ` clause is what
/// `forge_workspace::envelope::detect_inbound` keys on, so a member always
/// carries one. A resolved name is preferred; the raw id is only a fallback
/// the block drops, since an id is never a name to print.
fn member_line(message: &SlackMessage) -> String {
    let author = message.author.as_deref().or(message.user.as_deref()).unwrap_or("unknown");
    // A delete and a reaction are notices about a message, not the message:
    // both carry the message's `ts`, and neither may claim a thread clause
    // or a reply instruction, because the thing it names is gone or was
    // never the notice's own text.
    if message.deleted {
        return format!("{author}: {} [ts {} deleted]", message.text, message.ts);
    }
    if let Some(reaction) = &message.reaction {
        let verb = if reaction.added { "added" } else { "removed" };
        return format!(
            "{author}: reaction :{}: {verb} [ts {} reaction]",
            reaction.name, message.ts
        );
    }
    let mut out = format!("{author}: {} [ts {}", message.text, message.ts);
    // An edited message keeps its ts, so a correction must be marked or it
    // reads as a duplicate - and it goes before the thread clause, where
    // "thread edited" would otherwise parse as a thread that was edited.
    if message.edited.is_some() {
        out.push_str(" edited");
    }
    // Slack sends a parent with `thread_ts` equal to its own `ts`, so the
    // field alone cannot tell a reply from a thread's start. All three cases
    // are said outright, because the difference is what an agent gets wrong:
    // a reply names its parent, a parent names the thread it starts, and a
    // plain root carries the way to answer it in one clause.
    if let Some(thread) = message.thread_ts.as_deref()
        && thread != message.ts
    {
        let _ = write!(out, " in thread {thread}");
    } else if starts_thread(message) {
        let _ = write!(out, " starts thread {}", message.ts);
    } else {
        out.push_str(" at root - reply with its ts as thread_ts to answer in a thread");
    }
    out.push(']');
    for file in &message.files {
        let _ = write!(out, " [file {} {}]", file.id, file.name);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use forge_primitives::slack::{SlackFile, SlackFileShares, SlackReaction};

    fn slack_msg(text: &str) -> SlackMessage {
        SlackMessage {
            workspace: "acme".to_owned(),
            conversation: "D1".to_owned(),
            conversation_label: "U9".to_owned(),
            ts: "100.000001".to_owned(),
            thread_ts: None,
            user: Some("U9".to_owned()),
            author: None,
            text: text.to_owned(),
            parent_user_id: None,
            latest_reply: None,
            edited: None,
            files: Vec::new(),
            deleted: false,
            reaction: None,
        }
    }

    fn slack_msg_at(ts: &str, user: &str, text: &str) -> SlackMessage {
        SlackMessage { ts: ts.to_owned(), user: Some(user.to_owned()), ..slack_msg(text) }
    }

    /// The prose at a fixed moment below the default stale threshold, for the
    /// shape tests that do not exercise the age clause.
    fn fresh_prose(messages: &[SlackMessage]) -> String {
        to_prose(
            messages,
            Duration::from_secs(24 * 60 * 60),
            SystemTime::UNIX_EPOCH + Duration::from_secs(200),
        )
    }

    /// The ids in the prose are the arguments a reply takes: without them
    /// the agent cannot answer in the place the message came from.
    #[test]
    fn slack_prose_carries_the_ids_a_reply_needs() {
        let mut message = slack_msg("please look");
        message.thread_ts = Some("100.0".to_owned());
        message.files = vec![SlackFile {
            id: "F1".to_owned(),
            name: "notes.txt".to_owned(),
            url_private: "https://files.slack.com/x".to_owned(),
            shares: SlackFileShares::default(),
        }];

        let prose = fresh_prose(&[message]);
        assert!(prose.contains("D1"), "the conversation id is present: {prose}");
        assert!(prose.contains("100.000001"), "the ts is present: {prose}");
        assert!(prose.contains("in thread 100.0"), "the thread is present: {prose}");
        assert!(prose.contains("F1"), "the file id is present: {prose}");
    }

    /// The header and the `<author>: ` member line are a contract with
    /// `forge_workspace::envelope::detect_inbound`, so the whole shape is
    /// pinned: a reformat here silently reverts the block to painting nothing.
    #[test]
    fn slack_prose_names_the_workspace_and_the_author() {
        let prose = fresh_prose(&[slack_msg("hello there")]);
        assert_eq!(
            prose,
            "[Slack - workspace 'acme', U9] id D1 ts 100.000001\nU9: hello there [ts \
             100.000001 at root - reply with its ts as thread_ts to answer in a thread]",
            "the exact prose forge_workspace::envelope::detect_inbound keys on",
        );
    }

    /// A delete and a reaction are notices about a message, not message
    /// bodies: each names its `ts` and stops there. A thread clause on a
    /// deleted message would invite a reply to something that is gone.
    #[test]
    fn slack_prose_marks_a_delete_and_a_reaction_without_message_clauses() {
        let deleted =
            SlackMessage { text: "deploy is done".to_owned(), deleted: true, ..slack_msg("") };
        assert_eq!(
            member_line(&deleted),
            "U9: deploy is done [ts 100.000001 deleted]",
            "a delete names the ts and the marker",
        );
        let reaction = SlackMessage {
            text: String::new(),
            reaction: Some(SlackReaction { name: "white_check_mark".to_owned(), added: true }),
            ..slack_msg("")
        };
        assert_eq!(
            member_line(&reaction),
            "U9: reaction :white_check_mark: added [ts 100.000001 reaction]",
            "a reaction names the shortcode and the message it landed on",
        );
    }

    /// A block that waited, in the parked bucket or across a sweep gap, says
    /// how old its newest message is, before the member count. The oldest
    /// member is older still, so the label has to be read off the newest.
    #[test]
    fn a_stale_bundle_carries_its_age_in_the_header() {
        let day = 24 * 60 * 60;
        // Ten-digit seconds, as Slack sends them: the header takes the newest
        // by string order, which is only time order at that width.
        let oldest = 1_001_827_200;
        let prose = to_prose(
            &[
                slack_msg_at("1001827200.0", "alice", "hi"),
                slack_msg_at("1002000000.0", "bob", "there"),
            ],
            Duration::from_secs(day),
            SystemTime::UNIX_EPOCH + Duration::from_secs(oldest + 10 * day),
        );
        assert!(
            prose.starts_with(
                "[Slack - workspace 'acme', U9] id D1 ts 1002000000.0, 8d old (2 messages)\n"
            ),
            "the header carries the newest message's age: {prose}",
        );
    }

    /// A single message is marked the same way a bundle is: the clause is
    /// written by the header, not by the count branch.
    #[test]
    fn a_stale_single_message_carries_its_age() {
        let prose = to_prose(
            &[slack_msg("hi")],
            Duration::from_secs(3_600),
            SystemTime::UNIX_EPOCH + Duration::from_secs(100 + 3 * 3_600),
        );
        assert!(
            prose.starts_with("[Slack - workspace 'acme', U9] id D1 ts 100.000001, 3h old\n"),
            "a one-message block carries its age too: {prose}",
        );
    }

    /// The threshold is a floor: below it the header is untouched, at it the
    /// block is marked, and the label reads in hours up to two days and days
    /// from there. A future or unparseable ts carries nothing.
    #[test]
    fn a_stale_age_reads_hours_below_two_days_and_days_from_there() {
        let day = 24 * 60 * 60;
        let at = |age: u64| {
            stale_age_clause(
                "100.0",
                Duration::from_secs(day),
                SystemTime::UNIX_EPOCH + Duration::from_secs(100 + age),
            )
        };
        assert_eq!(at(day - 1), None, "below the threshold carries nothing");
        assert_eq!(at(day).as_deref(), Some(", 24h old"), "the threshold itself is marked");
        assert_eq!(at(2 * day - 1).as_deref(), Some(", 47h old"), "hours up to the day switch");
        assert_eq!(at(2 * day).as_deref(), Some(", 2d old"), "two days reads in days");
        assert_eq!(
            stale_age_clause(
                "100.0",
                Duration::ZERO,
                SystemTime::UNIX_EPOCH + Duration::from_secs(100),
            ),
            None,
            "zero turns the mark off, even for a fresh message",
        );
        assert_eq!(
            stale_age_clause(
                "100.0",
                Duration::from_secs(day),
                SystemTime::UNIX_EPOCH + Duration::from_secs(50),
            ),
            None,
            "a ts in the future carries nothing",
        );
        assert_eq!(
            stale_age_clause(
                "not-a-ts",
                Duration::from_secs(day),
                SystemTime::UNIX_EPOCH + Duration::from_secs(9 * day),
            ),
            None,
            "an unparseable ts carries nothing",
        );
    }

    /// A redelivered correction keeps the message's ts and would read as
    /// a duplicate of one already delivered; the marker is what says the
    /// text changed.
    #[test]
    fn a_bundle_marks_an_edited_member() {
        let mut message = slack_msg("deploy is RED");
        message.edited = Some("150.0".to_owned());

        let prose = fresh_prose(&[message]);
        assert!(
            prose.contains(
                "[ts 100.000001 edited at root - reply with its ts as thread_ts to answer in a \
                 thread]"
            ),
            "the correction is marked before the thread clause, in the member's own bracket: \
             {prose}",
        );
    }

    /// Every member keeps its own `ts`, because that is the handle an agent
    /// answers one message with without touching the others.
    #[test]
    fn a_bundle_names_every_member_with_its_own_ts() {
        let prose =
            fresh_prose(&[slack_msg_at("1.1", "alice", "hi"), slack_msg_at("1.2", "bob", "there")]);

        assert!(prose.contains("[ts 1.1 at root"), "the first member's ts: {prose}");
        assert!(prose.contains("[ts 1.2 at root"), "and the second's: {prose}");
        assert!(prose.contains("alice: hi"), "each member names its author: {prose}");
        assert!(prose.contains("bob: there"), "and so does the second: {prose}");
    }

    /// A reply belongs under the parent it answers, whatever order the wire
    /// handed the two over in - history pages arrive newest first.
    #[test]
    fn a_bundle_shows_thread_replies_under_their_parent() {
        let mut reply = slack_msg_at("1.3", "carol", "agreed");
        reply.thread_ts = Some("1.1".to_owned());

        let prose = fresh_prose(&[reply, slack_msg_at("1.1", "alice", "hi")]);

        let parent_at = prose.find("[ts 1.1").expect("the parent is present");
        let reply_at = prose.find("[ts 1.3").expect("the reply is present");
        assert!(reply_at > parent_at, "a reply is grouped under its parent: {prose}");
    }

    /// A parent ages out of the sweep window while its thread keeps moving,
    /// so a bundle can hold a reply whose parent it never saw. Without the
    /// parent's ts the agent cannot answer in that thread at all.
    #[test]
    fn a_reply_whose_parent_is_absent_still_carries_the_parent_ts() {
        let mut reply = slack_msg_at("1.3", "carol", "agreed");
        reply.thread_ts = Some("1.1".to_owned());

        let prose = fresh_prose(&[reply]);
        assert!(prose.contains("in thread 1.1"), "the parent ts must survive: {prose}");
        assert!(!prose.contains("at root"), "and a reply is never also said to be a root: {prose}");
    }

    /// The name the connector resolved is what the block shows. The raw id
    /// stays on the message and the block drops it, so the resolved name is
    /// the only one that reaches a reader.
    #[test]
    fn a_bundle_prefers_the_resolved_author_over_the_id() {
        let mut message = slack_msg_at("1.1", "U0ATEK2EAGP", "hi");
        message.author = Some("architect2".to_owned());

        let prose = fresh_prose(&[message]);
        assert!(prose.contains("architect2: hi"), "the resolved handle is shown: {prose}");
        assert!(!prose.contains("U0ATEK2EAGP"), "an id is never a name to print: {prose}");
    }

    /// A parent carries its own `ts` as `thread_ts`, so `in thread` would be
    /// a reply to itself. A parent whose thread has no replies starts
    /// nothing yet, so it reads as the root it still is.
    #[test]
    fn a_parent_with_no_replies_reads_as_a_root() {
        let mut parent = slack_msg_at("1.1", "alice", "hi");
        parent.thread_ts = Some("1.1".to_owned());

        let prose = fresh_prose(&[parent]);
        assert!(!prose.contains("in thread"), "no self-referential thread clause: {prose}");
        assert!(!prose.contains("starts thread"), "and no thread started yet: {prose}");
        assert!(prose.contains("at root"), "it is still a root: {prose}");
    }

    /// The daily standup is the case most often got wrong: a root message
    /// that started a thread reads like a plain root unless the envelope
    /// says so, and an agent that cannot tell them apart answers in the
    /// channel instead of under the message.
    #[test]
    fn a_thread_parent_says_it_starts_the_thread() {
        let mut standup = slack_msg_at("1.1", "alice", "standup time");
        standup.thread_ts = Some("1.1".to_owned());
        standup.latest_reply = Some("1.2".to_owned());

        let prose = fresh_prose(&[standup]);
        assert!(
            prose.contains("starts thread 1.1"),
            "a parent names the thread it starts: {prose}",
        );
        assert!(!prose.contains("at root"), "and is never read as a plain root: {prose}");
        assert!(!prose.contains("in thread"), "nor as a reply to itself: {prose}");
    }

    /// A plain root is the one case with no thread to name, so it carries
    /// the etiquette instead: answer it with its own ts as `thread_ts`,
    /// which starts the thread under it.
    #[test]
    fn a_plain_root_says_how_to_answer_in_a_thread() {
        let prose = fresh_prose(&[slack_msg_at("1.1", "alice", "hi")]);
        assert!(
            prose.contains("at root - reply with its ts as thread_ts to answer in a thread"),
            "a root carries the way to answer it: {prose}",
        );
    }
}
