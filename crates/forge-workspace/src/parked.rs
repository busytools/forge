//! Payloads that arrived while their slot had no live session, addressed
//! by `(org, project, label)` - the triple the `sessions` table is keyed
//! by.

use std::collections::HashMap;
use std::sync::Arc;

use crate::SessionSlot;
use crate::mcp::gotify::types::GotifyNotification;
use crate::mcp::peers::types::{PeerFailureReason, WrappedPrompt};

/// A cron prompt buffered for a sleeping slot: the raw prompt plus whether
/// this fire is overdue (delivered with a missed marker on drain), the
/// entry's identity, which the drained echo names, and the prompt uuid it
/// was parked under.
///
/// **The uuid is minted here, not at the drain.** The queue card, the chat
/// row and the transcript row are one message, so the id its delivery was
/// accepted under is the id every later carrier uses (#3076).
#[derive(Debug)]
pub(crate) struct PendingCron {
    pub text: String,
    pub missed: bool,
    pub cron_id: String,
    pub description: Option<String>,
    pub uuid: String,
}

/// Everything parked for one slot, in the order a connecting session
/// delivers it.
#[derive(Default)]
pub(crate) struct ParkedForSlot {
    pub peer: Vec<ParkedPeer>,
    pub cron: Vec<crate::crons::PendingCron>,
    pub gotify: Vec<GotifyNotification>,
    pub slack: Vec<ParkedSlack>,
}

/// One parked Slack batch, carrying the exact identity its delivery was
/// taken under: the subscription's project and team role, and the thread
/// stamp the pump decided for the block.
///
/// **The identity is stored, never derived from the parking slot.** A
/// fall-through delivery for a subscription's team role is parked on the
/// project's lead slot, so a release that recomputed the key from the slot
/// released the wrong mark and left the real claim in flight under a key
/// nothing would settle (#3225, C).
///
/// **The park holds its marks in flight; nothing is committed here.** The
/// pump answered `Held` for the block, so its cursor waits over the parked
/// messages, and the delivery marks stay claimed exactly as a routed
/// prompt's do. The claim travels to the drain and commits only when the
/// parked prompt starts; an expired park releases it, and the sweep's next
/// pass - its cursor still below the messages - re-offers them (#3284). A
/// park that committed here advanced the cursor past messages nothing had
/// run, and the release could not move it back: the block was lost.
#[derive(Debug)]
pub(crate) struct ParkedSlack {
    pub(crate) project: String,
    pub(crate) team_role: Option<String>,
    pub(crate) messages: Vec<forge_primitives::slack::SlackMessage>,
    /// What the drain may write when the parked prompt starts: the class the
    /// pass matched the block under (whether a reply high-water records), the
    /// replies another hand-off held in flight below which it must stop, and
    /// the outstanding edit corrections the pass's read-through threads owe.
    /// The pump cannot write any of it at park time (a park may never run),
    /// so it settles with the prompt's start (`SlackHeldDelivery::commit`).
    pub(crate) thread_stamp: crate::handoff::ThreadStamp,
}

/// One peer message waiting for its slot to connect, with the seat that
/// sent it.
///
/// The sender rides here for the DELIVERY ACK alone: if the spawn this
/// waited on fails, the bucket is dropped and the sender is told. It is
/// not outstanding-ask tracking - nothing looks an entry up by id, and
/// nothing here survives the delivery.
pub(crate) struct ParkedPeer {
    pub(crate) sender: SessionSlot,
    pub(crate) wrapped: WrappedPrompt,
    /// The prompt uuid minted when the delivery was parked. The drain
    /// dispatches under this id rather than minting a fresh one, so the id
    /// the sender's delivery was accepted under survives to the chat row.
    pub(crate) uuid: String,
}

/// Parked payloads, one bucket per slot.
pub(crate) type ParkedMap = HashMap<SessionSlot, ParkedForSlot>;

impl crate::Workspace {
    /// Park a peer prompt for `slot`, drained by the session that next
    /// connects as that slot. Returns the prompt uuid it was parked under,
    /// minted here so the drain keeps one identity for the message.
    pub(crate) fn park_peer_prompt(
        &self,
        slot: &SessionSlot,
        sender: &SessionSlot,
        wrapped: WrappedPrompt,
    ) -> String {
        let uuid = forge_sdk::request_id::next_prompt_id();
        self.parked_by_slot.lock().entry(slot.clone()).or_default().peer.push(ParkedPeer {
            sender: sender.clone(),
            wrapped,
            uuid: uuid.clone(),
        });
        uuid
    }

    /// Whether `slot`'s bucket still holds the peer prompt with `id`. The
    /// wake path parks before it dispatches a spawn, so an entry the spawn's
    /// own failure expired means the delivery was not accepted.
    pub(crate) fn peer_prompt_is_parked(
        &self,
        slot: &SessionSlot,
        id: &crate::mcp::peers::types::MessageId,
    ) -> bool {
        self.parked_by_slot
            .lock()
            .get(slot)
            .is_some_and(|bucket| bucket.peer.iter().any(|parked| parked.wrapped.id == *id))
    }

    /// Park a fired cron prompt for `slot`, missed-marked when it came
    /// due while the owner was asleep. The entry's identity rides along so
    /// the drained echo can name the schedule it came from. Returns the
    /// prompt uuid it was parked under, minted here so the drain keeps one
    /// identity for the message.
    pub(crate) fn park_cron(
        &self,
        slot: &SessionSlot,
        cron: &forge_primitives::CronEntry,
        missed: bool,
    ) -> String {
        let uuid = forge_sdk::request_id::next_prompt_id();
        self.parked_by_slot.lock().entry(slot.clone()).or_default().cron.push(
            crate::crons::PendingCron {
                text: cron.prompt.clone(),
                missed,
                cron_id: cron.id.as_str().to_owned(),
                description: cron.description.clone(),
                uuid: uuid.clone(),
            },
        );
        uuid
    }

    /// Park a Gotify notification for `slot`.
    pub(crate) fn park_gotify(&self, slot: &SessionSlot, notification: GotifyNotification) {
        self.parked_by_slot.lock().entry(slot.clone()).or_default().gotify.push(notification);
    }

    /// Park a Slack batch for `slot`, carrying the identity its claim was
    /// taken under.
    pub(crate) fn park_slack(&self, slot: &SessionSlot, batch: ParkedSlack) {
        self.parked_by_slot.lock().entry(slot.clone()).or_default().slack.push(batch);
    }

    /// Fire the park gate, if a test installed one. It runs before the
    /// conditional park takes the live registry's lock, so a test can close
    /// the thread in exactly the window between the delivery's lookup and
    /// the park (#3284, judge L3).
    pub(crate) fn run_slack_park_gate(&self) {
        #[cfg(not(any(test, feature = "testing")))]
        let _ = self;
        #[cfg(any(test, feature = "testing"))]
        if let Some(gate) = self.slack_park_gate.lock().as_mut() {
            gate();
        }
    }

    /// Install the park gate. Unit-test-only: see
    /// [`Self::run_slack_park_gate`].
    #[cfg(test)]
    pub(crate) fn set_slack_park_gate(&self, gate: Box<dyn FnMut() + Send>) {
        *self.slack_park_gate.lock() = Some(gate);
    }

    /// Park a Slack batch in a test, claiming the marks the way a spawn
    /// would and keying them from the slot for convenience. Tests that
    /// exercise the stored identity build the [`ParkedSlack`] themselves.
    #[cfg(test)]
    pub(crate) fn park_slack_for_test(
        &self,
        slot: &SessionSlot,
        messages: Vec<forge_primitives::slack::SlackMessage>,
    ) {
        let team_role = (!slot.is_orchestrator()).then(|| slot.label());
        let (claimed, _held) = self.slack.slack_delivery_claim(slot.project(), team_role, messages);
        self.park_slack(
            slot,
            ParkedSlack {
                project: slot.project().to_owned(),
                team_role: team_role.map(str::to_owned),
                messages: claimed,
                thread_stamp: crate::handoff::ThreadStamp::none(),
            },
        );
    }

    /// Take (and clear) everything parked for the connecting session's
    /// slot. The caller passes the triple it was spawned with, rather
    /// than resolving one from its cwd: a cwd under no configured
    /// project would resolve to nothing and leave the payloads parked
    /// forever, silently.
    pub(crate) fn take_parked_for_slot(&self, slot: &SessionSlot) -> ParkedForSlot {
        self.parked_by_slot.lock().remove(slot).unwrap_or_default()
    }

    /// Drop everything parked for `slot`, acknowledging each peer message
    /// back to its sender so a message that never landed is not left
    /// looking delivered. A parked Slack batch's claim is released for the
    /// sweep to re-offer (recorded with a warning; its sender is the channel,
    /// not a seat), and a dropped Gotify notification has no sender to tell
    /// and is logged.
    pub(crate) fn expire_parked_for_slot(
        self: &Arc<Self>,
        slot: &SessionSlot,
        reason: PeerFailureReason,
    ) {
        let Some(parked) = self.parked_by_slot.lock().remove(slot) else { return };
        for entry in parked.peer {
            self.notice_undelivered_message(&entry.sender, slot, reason);
        }
        for notification in parked.gotify {
            tracing::warn!(
                target: "forge_workspace::spawn",
                org = %slot.org(),
                project = %slot.project(),
                label = %slot.label(),
                app = %notification.app,
                title = %notification.title,
                "gotify notification dropped: the spawn it was parked for failed",
            );
        }
        for batch in parked.slack {
            // **The park's in-flight claim is withdrawn with the drop**,
            // under the identity it was taken under - never a key recomputed
            // from the parking slot, which is the lead's for a fall-through
            // delivery taken under a team role (#3225, C). The delivery was
            // never committed - the prompt it waited for will never run - so
            // its marks go back (a release gives back whatever mark the
            // message carries, the contract for a never-committed claim) and
            // the next sweep - whose cursor the park's `Held` answer held
            // below the messages - re-offers them instead of passing over
            // them (#3284).
            self.slack.slack_delivery_release(
                &batch.project,
                batch.team_role.as_deref(),
                &batch.messages,
            );
            for message in &batch.messages {
                tracing::warn!(
                    target: "forge_workspace::spawn",
                    org = %slot.org(),
                    project = %slot.project(),
                    label = %slot.label(),
                    conversation = %message.conversation,
                    ts = %message.ts,
                    "slack message released for re-offer: the spawn it was parked for failed",
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::ParkedForSlot;
    use crate::SessionSlot;
    use crate::mcp::peers::types::{MessageId, PeerFailureReason, WrappedKind, WrappedPrompt};
    use crate::protocol::SessionUpdate;

    fn slot(label: Option<&str>) -> SessionSlot {
        SessionSlot::for_label("TestOrg", "parked-proj", label)
    }

    fn sender() -> SessionSlot {
        SessionSlot::for_label("TestOrg", "sender-proj", None)
    }

    fn wrapped(id: &MessageId, body: &str) -> WrappedPrompt {
        WrappedPrompt {
            id: id.clone(),
            kind: WrappedKind::Message,
            sender_name: "forge".to_owned(),
            sender_org: "Personal".to_owned(),
            body: body.to_owned(),
        }
    }

    /// A cron entry carrying what a park reads: the id, the prompt and a
    /// description.
    fn cron(id: &str, prompt: &str) -> forge_primitives::cron::CronEntry {
        use forge_primitives::cron::{CronEntry, CronId, CronKind};
        CronEntry {
            id: CronId::from(id),
            project_name: "parked-proj".to_owned(),
            kind: CronKind::Recurring("0 9 * * *".to_owned()),
            prompt: prompt.to_owned(),
            created_at: std::time::SystemTime::UNIX_EPOCH,
            description: Some(format!("{id} summary")),
            last_fire: None,
            next_fire: std::time::SystemTime::UNIX_EPOCH,
            team_role: None,
            wake: true,
        }
    }

    /// A payload parked for a sleeping project is taken by the session
    /// that connects as that slot, and the take is a drain, not a read.
    #[test]
    fn a_parked_payload_lands_on_the_slots_connect() {
        let (ws, _rx) = crate::Workspace::testing_stub();
        let id = MessageId::mint();
        ws.park_peer_prompt(&slot(None), &sender(), wrapped(&id, "are you up?"));

        let taken = ws.take_parked_for_slot(&slot(None));
        assert_eq!(taken.peer.len(), 1, "the slot's own connect takes its bucket");
        assert_eq!(taken.peer[0].wrapped.id, id, "and it is the payload that was parked");
        assert!(
            ws.take_parked_for_slot(&slot(None)).peer.is_empty(),
            "the take drains: a second connect does not re-deliver",
        );
    }

    /// All four parked kinds live in the one bucket, so a cron and a peer
    /// prompt parked for the same slot come back together.
    #[test]
    fn one_bucket_holds_every_kind() {
        let (ws, _rx) = crate::Workspace::testing_stub();
        let id = MessageId::mint();
        ws.park_peer_prompt(&slot(None), &sender(), wrapped(&id, "are you up?"));
        ws.park_cron(&slot(None), &cron("c1", "morning reminder"), true);

        let taken: ParkedForSlot = ws.take_parked_for_slot(&slot(None));
        assert_eq!(taken.peer.len(), 1, "the peer prompt is here");
        assert_eq!(taken.cron.len(), 1, "and so is the cron");
        assert!(taken.cron[0].missed, "with its missed mark intact");
        assert_eq!(taken.cron[0].cron_id, "c1", "and the entry it came from");
        assert_eq!(taken.cron[0].description.as_deref(), Some("c1 summary"));
    }

    /// The label is half the address. A payload parked for a team thread
    /// must not land on the project's orchestrator, which is the silent miss this
    /// bucket shape exists to prevent.
    #[test]
    fn a_threads_parked_payload_is_not_the_orchestrators() {
        let (ws, _rx) = crate::Workspace::testing_stub();
        let id = MessageId::mint();
        ws.park_peer_prompt(&slot(Some("planner")), &sender(), wrapped(&id, "planner"));

        assert!(
            ws.take_parked_for_slot(&slot(None)).peer.is_empty(),
            "the orchestrator does not drain a thread's bucket",
        );
        assert_eq!(
            ws.take_parked_for_slot(&slot(Some("planner"))).peer.len(),
            1,
            "the thread drains its own",
        );
    }

    /// The org is part of the key: a payload parked for one org's project
    /// is not drained by a session under another org that happens to share
    /// the project name.
    #[test]
    fn a_parked_payload_is_not_drained_across_orgs() {
        let (ws, _rx) = crate::Workspace::testing_stub();
        let id = MessageId::mint();
        ws.park_peer_prompt(
            &SessionSlot::orchestrator("OtherOrg", "parked-proj"),
            &sender(),
            wrapped(&id, "elsewhere"),
        );

        assert!(
            ws.take_parked_for_slot(&slot(None)).peer.is_empty(),
            "TestOrg's slot does not take OtherOrg's bucket",
        );
    }

    /// A spawn that never connects expires what it parked: the sender is
    /// told its message never landed, and the bucket does not survive to
    /// leak into a later session.
    ///
    /// This is the delivery-ack path, and it is the whole reason the
    /// parked entry carries a sender - with the ask registry gone, nothing
    /// else knows who to tell.
    #[test]
    fn expiring_a_slot_acknowledges_its_parked_messages_to_the_sender() {
        let (ws, mut rx) = crate::Workspace::testing_stub();
        let id = MessageId::mint();
        ws.park_peer_prompt(&slot(None), &sender(), wrapped(&id, "are you up?"));

        ws.expire_parked_for_slot(&slot(None), PeerFailureReason::TargetConnectionFailed);

        let mut echo = None;
        while let Ok(frame) = rx.try_recv() {
            if let SessionUpdate::PeerEnvelopeAppended { key, wrapped, .. } =
                std::sync::Arc::unwrap_or_clone(frame.update)
            {
                echo = Some((key, wrapped));
            }
        }
        let (key, notice) = echo.expect("the notice is painted for the sender");
        assert_eq!(key, sender(), "the notice lands on the sender, not the target");
        assert!(
            matches!(notice.kind, WrappedKind::DeliveryFailureNotice),
            "and it is the delivery failure, not a peer message",
        );
        assert_eq!(
            notice.sender_name, "parked-proj",
            "the notice names the seat that never took the message",
        );
        assert!(
            ws.take_parked_for_slot(&slot(None)).peer.is_empty(),
            "and the bucket is gone, so a later connect cannot deliver it",
        );
    }
}
