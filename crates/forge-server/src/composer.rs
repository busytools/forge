//! The composer's live state: whether a seat is compacting and the landed
//! dictation nobody has sent yet.
//!
//! The wire announces each of these once and retains nothing, so what a
//! composer draws is folded here from the stream. A view that attaches to an
//! already-running session reads none of it from the core, which is why it
//! lives beside the surface rather than in the view - and for the landed
//! words it is also the point: a page that reloads between the landing and
//! the send reads them back from the record rather than losing them (#1360).

use std::collections::{HashMap, HashSet};

use forge_primitives::Message;
use forge_primitives::SessionSlot;

use crate::SessionUpdate;

/// What the core's own reads cannot answer: the compaction the CLI announced
/// on the status frame and the landed take nobody sent.
#[derive(Default, Clone)]
pub struct Composer {
    compacting: HashSet<SessionSlot>,
    /// The last landed take's words per seat, kept until a prompt carries
    /// them away: the wire lands them once, to the connection that dictated,
    /// and a page that reloads before the send reads them back from here.
    landed: HashMap<SessionSlot, Landed>,
    /// The newest landing generation written per seat.
    ///
    /// **A landing is written once**, though two writers reach this record:
    /// the transport's fold, in stream order, and the connection's write where
    /// the seat's dirty mark is taken, which can run ahead of the fold. Without
    /// the high-water a late re-apply after a send would put already-sent
    /// words back, and an out-of-order older landing would replace newer words.
    applied: HashMap<SessionSlot, u64>,
    /// The newest landing generation the FOLD has applied per seat.
    ///
    /// **A send spends only what the fold has applied.** The eager write can
    /// run ahead of the fold, so a landing newer than this watermark belongs
    /// to a take the send in front of it never saw; removing it would lose
    /// the reader's unsent words with no frame left to restore them.
    folded: HashMap<SessionSlot, u64>,
}

/// A landed take's words, as the record re-hands them: what would have gone
/// into the draft, whether the take was partial, and the take's generation -
/// the landing memory's discriminator, so a re-hand is read as the same words
/// rather than a new landing.
#[derive(Clone, serde::Serialize, serde::Deserialize)]
pub struct Landed {
    pub text: String,
    pub truncated: bool,
    pub generation: u64,
    /// The surface whose own capture began the take, as the stream carried
    /// it: the words are that surface's to place, and the record says so on
    /// every re-hand.
    #[serde(default)]
    pub surface: Option<String>,
}

impl Composer {
    /// **The connection's write, where the seat's dirty mark is taken.** The
    /// same words the fold will apply, written early so the seat patch that
    /// mark buys carries them. It advances the WRITTEN high-water only: the
    /// fold's own watermark stays where the fold is, so a send in front of
    /// this landing cannot spend it.
    pub fn early_landing(
        &mut self,
        key: &SessionSlot,
        text: &str,
        truncated: bool,
        generation: u64,
        surface: Option<&str>,
    ) {
        self.write_if_newer(key, text, truncated, generation, surface);
    }

    /// Write a landing unless one at or above its generation already stands.
    fn write_if_newer(
        &mut self,
        key: &SessionSlot,
        text: &str,
        truncated: bool,
        generation: u64,
        surface: Option<&str>,
    ) {
        if self.applied.get(key).is_some_and(|seen| *seen >= generation) {
            return;
        }
        self.applied.insert(key.clone(), generation);
        self.landed.insert(
            key.clone(),
            Landed {
                text: text.to_owned(),
                truncated,
                generation,
                surface: surface.map(str::to_owned),
            },
        );
    }

    /// Fold one update in: the compaction the CLI announced and the landed
    /// take's words.
    pub fn apply(&mut self, update: &SessionUpdate) {
        match update {
            // **A landing is the seat's until it is sent** (#1360). The wire
            // hands one to its own dictating connection and retains nothing,
            // so a reload in between used to lose the words. A later failure
            // (any other outcome) leaves the older words standing - the
            // reader never sent them.
            SessionUpdate::DictateEnded {
                key,
                outcome: crate::surface::DictateOutcome::Landed { text, truncated },
                generation,
                surface,
                ..
            } => {
                // **The fold's own watermark advances even when an earlier
                // eager write already holds these words**, because a send
                // that follows the landing in stream order may spend them.
                let folded = self.folded.entry(key.clone()).or_insert(0);
                if *generation > *folded {
                    *folded = *generation;
                }
                self.write_if_newer(key, text, *truncated, *generation, surface.as_deref());
            }
            // **The dock's answer is a send too** (#1360): a reader who dictated
            // into an ask's own box sends the words through `Respond*`, which
            // writes no user row - so a resolution whose words ARE the landed
            // ones takes them with it. Any other answer leaves them: the
            // reader has still not sent those words.
            SessionUpdate::PendingInteractionResolved {
                key, answered_with: Some(words), ..
            } => {
                // The answer spends a landing carrying exactly its words,
                // wherever the fold stands: the words are the proof.
                self.spend(key, Some(words));
            }
            // **A person's send takes the words away, and nothing else** (#1360).
            // A user row is a prompt OR a tool-result envelope - the CLI
            // answers every tool call with one, and a compaction or an
            // interrupt writes more - so the frame's kind alone would drop
            // the words seconds after they landed, mid-turn. `source` says
            // who dispatched it, and only `You` is a person's send (#2198's
            // rule): a tool result carries none, and forge's own machinery
            // (auto-continue, a thread kick) carries `Forge`.
            //
            // **A send spends only the words the fold has applied.** A
            // landing newer than the fold's own progress belongs to a take
            // the send in front of it never saw; removing it would lose the
            // reader's unsent words with nothing left to restore them.
            SessionUpdate::ChatAppended {
                key,
                source: Some(forge_workspace::PromptSource::You),
                ..
            } => {
                self.spend(key, None);
            }
            // **A compaction dies with the session running it.** A seat that
            // died mid-compaction and one replaced under it would otherwise
            // read "compacting this session" until forge restarts.
            SessionUpdate::ConnectionFailed { key, .. } => {
                self.compacting.remove(key);
            }
            SessionUpdate::SessionReplaced { key, .. } => {
                self.compacting.remove(key);
                // The occupant changed, so the generations it applied cannot
                // be compared with the new one's: the words it left standing
                // keep their own entry, and the watermarks start over rather
                // than growing for every seat that ever dictated.
                self.applied.remove(key);
                self.folded.remove(key);
            }
            // The CLI announces a compaction on the status frame and
            // clears it with a null, which is the only place either is
            // said. Everything else on the conversation is the chat's.
            SessionUpdate::ChatAppended { key, msg, .. } => {
                if let Message::System { subtype, data, .. } = msg
                    && subtype == "status"
                {
                    let field = data.get("status");
                    if field.and_then(serde_json::Value::as_str) == Some("compacting") {
                        self.compacting.insert(key.clone());
                    } else if field.is_some_and(serde_json::Value::is_null) {
                        self.compacting.remove(key);
                    }
                }
            }
            _ => {}
        }
    }

    pub fn compacting(&self, slot: &SessionSlot) -> bool {
        self.compacting.contains(slot)
    }

    /// The words a landed take left that nobody has sent yet, if there are any.
    pub fn landed(&self, slot: &SessionSlot) -> Option<&Landed> {
        self.landed.get(slot)
    }

    /// A write sent the seat's words through a path this fold does not see -
    /// a review or document comment - so the take they came from is spent.
    ///
    /// **Only the landed words take them.** A comment about something else
    /// leaves the take's words in the seat: the reader has still not sent
    /// them (#2283).
    pub fn sent(&mut self, slot: &SessionSlot, words: &str) {
        if self.landed.get(slot).is_some_and(|landed| landed.text == words) {
            self.landed.remove(slot);
        }
    }

    /// A send's spend, decided by what the FOLD has applied.
    ///
    /// **Only the fold writes it.** A connection writing the spend at its
    /// dirty mark would decide with the fold's CURRENT watermark rather than
    /// the frame's own position, so a connection lagging behind the fold
    /// could process an older send after the fold had applied a newer
    /// landing and remove words nobody sent. One ordered writer keeps a
    /// landing newer than the send standing, and a watcher's cleared notice
    /// still reaches its patch, because the coalesced re-read runs after
    /// this apply.
    ///
    /// `words` is what the send carried: `None` for a person's prompt, which
    /// spends whatever the fold has applied, and the answer's own words for
    /// a dock answer, which spends only a landing carrying exactly them.
    fn spend(&mut self, slot: &SessionSlot, words: Option<&str>) {
        if let Some(words) = words {
            self.sent(slot, words);
            return;
        }
        let spendable = self.landed.get(slot).is_some_and(|landed| {
            self.folded.get(slot).is_some_and(|seen| *seen >= landed.generation)
        });
        if spendable {
            self.landed.remove(slot);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::surface::DictateOutcome;

    fn seat() -> SessionSlot {
        SessionSlot::orchestrator("TestOrg", "proj")
    }

    fn landed(text: &str, generation: u64) -> SessionUpdate {
        SessionUpdate::DictateEnded {
            key: seat(),
            outcome: DictateOutcome::Landed { text: text.to_owned(), truncated: false },
            generation,
            surface: None,
            initiator: None,
        }
    }

    fn a_prompt() -> SessionUpdate {
        let msg: Message = serde_json::from_value(serde_json::json!({
            "type": "user",
            "session_id": "s1",
            "message": {"role": "user", "content": "sent"},
        }))
        .expect("a user frame");
        SessionUpdate::ChatAppended {
            key: seat(),
            msg,
            source: Some(forge_workspace::PromptSource::You),
        }
    }

    fn a_user_row() -> Message {
        serde_json::from_value(serde_json::json!({
            "type": "user",
            "session_id": "s1",
            "message": {"role": "user", "content": "words"},
        }))
        .expect("a user frame")
    }

    /// A tool-result envelope: the CLI answers every tool call with one of
    /// these, and it is a user row.
    fn a_tool_result() -> SessionUpdate {
        let msg: Message = serde_json::from_value(serde_json::json!({
            "type": "user",
            "session_id": "s1",
            "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "tu1", "content": "ok"},
            ]},
        }))
        .expect("a tool-result frame");
        SessionUpdate::ChatAppended { key: seat(), msg, source: None }
    }

    #[test]
    fn a_tool_result_does_not_take_the_words() {
        let mut composer = Composer::default();
        composer.apply(&landed("mine", 1));
        composer.apply(&a_tool_result());
        assert_eq!(
            composer.landed(&seat()).map(|words| words.text.as_str()),
            Some("mine"),
            "the CLI answers every tool call with a user row - a turn's own work must not \
             swallow words the reader has not sent",
        );
    }

    #[test]
    fn an_answer_carrying_the_landed_words_takes_them() {
        let mut composer = Composer::default();
        composer.apply(&landed("the dictated answer", 5));
        composer.apply(&SessionUpdate::PendingInteractionResolved {
            key: seat(),
            tool_id: "tu-ask".to_owned(),
            question_index: None,
            answered_with: Some("a different pick's words".to_owned()),
        });
        assert_eq!(
            composer.landed(&seat()).map(|words| words.text.as_str()),
            Some("the dictated answer"),
            "an answer that is not the landed words leaves them - the reader has not sent them",
        );
        composer.apply(&SessionUpdate::PendingInteractionResolved {
            key: seat(),
            tool_id: "tu-ask".to_owned(),
            question_index: None,
            answered_with: Some("the dictated answer".to_owned()),
        });
        assert!(
            composer.landed(&seat()).is_none(),
            "and the answer carrying exactly them takes them, which is #1309's rule kept",
        );
    }

    #[test]
    fn forges_own_machinery_does_not_take_the_words() {
        let mut composer = Composer::default();
        composer.apply(&landed("mine", 1));
        composer.apply(&SessionUpdate::ChatAppended {
            key: seat(),
            msg: a_user_row(),
            source: Some(forge_workspace::PromptSource::Forge),
        });
        assert_eq!(
            composer.landed(&seat()).map(|words| words.text.as_str()),
            Some("mine"),
            "a thread kick or an auto-continue is not the reader's send",
        );
    }

    #[test]
    fn a_landing_is_kept_until_a_prompt_carries_it_away() {
        let mut composer = Composer::default();
        composer.apply(&landed("first words", 3));
        let kept = composer.landed(&seat()).expect("the words are kept");
        assert_eq!(kept.text, "first words");
        assert_eq!(kept.generation, 3, "with the take's own number");

        composer.apply(&a_prompt());
        assert!(
            composer.landed(&seat()).is_none(),
            "the sent prompt takes the words with it, so nothing already sent is handed back",
        );
    }

    #[test]
    fn a_failed_take_leaves_the_unsent_words_standing() {
        let mut composer = Composer::default();
        composer.apply(&landed("mine", 1));
        composer.apply(&SessionUpdate::DictateEnded {
            key: seat(),
            outcome: DictateOutcome::Failed,
            generation: 2,
            surface: None,
            initiator: None,
        });
        assert_eq!(
            composer.landed(&seat()).map(|words| words.text.as_str()),
            Some("mine"),
            "the reader never sent the older words, so a later failure leaves them",
        );
    }

    /// **A compaction dies with the session that was running it.** A seat
    /// that died mid-compaction, or one replaced under it, would otherwise
    /// read "compacting this session" until forge restarts.
    #[test]
    fn a_death_or_a_replacement_ends_the_compaction() {
        fn status() -> SessionUpdate {
            let msg: Message = serde_json::from_value(serde_json::json!({
                "type": "system", "session_id": "s1", "subtype": "status", "status": "compacting",
            }))
            .expect("a status frame");
            SessionUpdate::ChatAppended { key: seat(), msg, source: None }
        }
        let replacement = SessionUpdate::SessionReplaced {
            key: seat(),
            session_id: forge_primitives::SessionId::new("new"),
            cwd: "/tmp".to_owned(),
            current_model: forge_primitives::runtime::CurrentModel::new("m", "m", "m"),
            available_models: Vec::new(),
            mode: None,
            history: Vec::new(),
            dropped: 0,
            compaction_count: 0,
        };
        for end in [
            SessionUpdate::ConnectionFailed { key: seat(), message: "the CLI exited".to_owned() },
            replacement,
        ] {
            let mut composer = Composer::default();
            composer.apply(&status());
            assert!(composer.compacting(&seat()), "precondition: the frame set it");

            composer.apply(&end);

            assert!(!composer.compacting(&seat()), "the seat is not compacting any more: {end:?}");
        }
    }

    #[test]
    fn a_newer_landing_replaces_the_older_words() {
        let mut composer = Composer::default();
        composer.apply(&landed("first", 1));
        composer.apply(&landed("second", 2));
        assert_eq!(
            composer.landed(&seat()).map(|words| words.text.as_str()),
            Some("second"),
            "the newest landing is what the record re-hands",
        );
    }

    /// **A landing is applied once.** Two writers reach this fold (the
    /// transport's and the connection's, where the seat mark is taken), and
    /// the second can lag; a re-apply after a send must not put sent words
    /// back into the seat.
    #[test]
    fn a_lagging_re_apply_does_not_restore_sent_words() {
        let mut composer = Composer::default();
        composer.apply(&landed("mine", 3));
        composer.apply(&a_prompt());
        assert!(composer.landed(&seat()).is_none(), "precondition: the send spent them");

        composer.apply(&landed("mine", 3));
        assert!(composer.landed(&seat()).is_none(), "the same landing applied again is not news");
    }

    /// **An older landing cannot replace a newer one**, whatever order the
    /// two writers reach the fold in.
    #[test]
    fn an_older_landing_does_not_replace_a_newer_one() {
        let mut composer = Composer::default();
        composer.apply(&landed("second", 2));
        composer.apply(&landed("first", 1));
        assert_eq!(
            composer.landed(&seat()).map(|words| words.text.as_str()),
            Some("second"),
            "the newest applied generation is what stands",
        );
    }

    /// **A send does not spend a landing newer than it.** The early write can
    /// run ahead of the fold, and a prompt sent before that landing was
    /// folded is not the landing's send: removing it would lose the reader's
    /// unsent words with nothing left to restore them.
    #[test]
    fn a_send_does_not_spend_a_landing_the_fold_has_not_applied() {
        let mut composer = Composer::default();
        composer.early_landing(&seat(), "second", false, 2, None);
        composer.apply(&a_prompt());
        assert!(
            composer.landed(&seat()).is_some(),
            "a send in front of the landing spent words it never saw",
        );

        // The fold catches up in stream order, and the next send spends them.
        composer.apply(&landed("second", 2));
        assert_eq!(
            composer.landed(&seat()).map(|words| words.text.as_str()),
            Some("second"),
            "the fold's own apply kept the words the early write carried",
        );
        composer.apply(&a_prompt());
        assert!(composer.landed(&seat()).is_none(), "the send after the landing spends it");
    }

    /// **A dock answer carrying the exact words spends them even ahead of the
    /// fold**: the reader answered with those words, which is the send itself.
    #[test]
    fn a_dock_answer_spends_the_exact_words_it_carries() {
        let mut composer = Composer::default();
        composer.early_landing(&seat(), "mine", false, 2, None);
        composer.apply(&SessionUpdate::PendingInteractionResolved {
            key: seat(),
            tool_id: "tu-ask".to_owned(),
            question_index: None,
            answered_with: Some("mine".to_owned()),
        });
        assert!(composer.landed(&seat()).is_none(), "the answer sent those exact words");
    }
}
