//! The held vault call.
//!
//! A vault operation an agent asks for parks here, in the vault family's own
//! registry, until the person at a client answers it: the blocked MCP handler
//! awaits a oneshot this module hands back, and no operation runs in the vault
//! unless that answer approved it.
//!
//! The registry is both halves of the ask seam. It is the [`AskSource`] the
//! host reads for its needs-you mark and its dock, and it reports every
//! arrival and settlement through the [`AskSink`] the host handed in, so the
//! host numbers the ask without knowing what it is. What the ask is, and what
//! answering it means, stay here.
//!
//! **The lock state is not stored here.** The draft is parked without it and
//! stamped from the live session on every read and every re-base, which is
//! what lets a card whose sibling unlocked first re-base to an ordinary
//! approve card.

use std::collections::HashMap;
use std::sync::Arc;

use forge_primitives::vault::{
    VaultAskAnswer, VaultAskDecision, VaultAskEnding, VaultBatchDraft, VaultDraft,
};
use forge_primitives::{Ask, AskSink, AskSource, PendingAsk, PendingInteractionKind, SessionSlot};
use parking_lot::{Mutex, RwLock};
use uuid::Uuid;

use crate::vault::{VaultEmit, VaultSession, VaultUpdate};

/// What a parked ask holds: one call's draft or a batch's.
#[derive(Clone)]
enum ParkedDraft {
    Single(VaultDraft),
    Batch(VaultBatchDraft),
}

impl ParkedDraft {
    fn id(&self) -> Uuid {
        match self {
            Self::Single(draft) => draft.id,
            Self::Batch(draft) => draft.id,
        }
    }

    fn with_unlock_state(self, needs_unlock: bool) -> Self {
        match self {
            Self::Single(draft) => Self::Single(draft.with_unlock_state(needs_unlock)),
            Self::Batch(draft) => Self::Batch(draft.with_unlock_state(needs_unlock)),
        }
    }

    fn pending_ask(self) -> PendingAsk {
        match self {
            Self::Single(draft) => PendingAsk::Vault(Box::new(draft)),
            Self::Batch(draft) => PendingAsk::VaultBatch(Box::new(draft)),
        }
    }

    fn emit_pending(&self, emit: &dyn VaultEmit, key: SessionSlot, needs_unlock: bool) {
        match self {
            Self::Single(draft) => {
                let _ = emit.emit(VaultUpdate::AskPending {
                    key,
                    draft: Box::new(draft.clone().with_unlock_state(needs_unlock)),
                });
            }
            Self::Batch(draft) => {
                let _ = emit.emit(VaultUpdate::BatchAskPending {
                    key,
                    draft: Box::new(draft.clone().with_unlock_state(needs_unlock)),
                });
            }
        }
    }
}

/// One vault call held for a decision: who asked, the draft the card draws,
/// and the sender the blocked tool handler awaits.
struct ParkedVaultAsk {
    seat: SessionSlot,
    draft: ParkedDraft,
    sender: Option<tokio::sync::oneshot::Sender<VaultAskAnswer>>,
    /// The lock state last stamped on this card: what the park-time frame
    /// carried, or the last rebase's stamp. A rebase pushes a restamped frame
    /// only when the live state differs, so an unchanged state emits nothing.
    stamped: bool,
}

/// The ending an answer states, emitted when the answer takes the entry.
fn ending_of(answer: &VaultAskAnswer) -> VaultAskEnding {
    match &answer.decision {
        VaultAskDecision::Approve => VaultAskEnding::Approved,
        VaultAskDecision::SendBack { .. } => VaultAskEnding::SentBack,
        VaultAskDecision::Decline => VaultAskEnding::Declined,
    }
}

/// The ending's wire spelling, for the lifecycle record.
fn ending_name(ending: VaultAskEnding) -> &'static str {
    match ending {
        VaultAskEnding::Approved => "approved",
        VaultAskEnding::SentBack => "sent_back",
        VaultAskEnding::Declined => "declined",
        VaultAskEnding::Abandoned => "abandoned",
    }
}

/// Everything the registry holds under its one lock: the calls parked for a
/// person's answer and the live call intents of each seat.
struct Registry {
    parked: HashMap<Uuid, ParkedVaultAsk>,
    intents: HashMap<Uuid, SessionSlot>,
}

/// A begun call's intent to park cards for its seat. The call registers every
/// card through it while it is live; the seat's teardown sweep removes it, so
/// a call whose prepare or unlock window spans the teardown parks nothing for
/// the dead seat. Dropping it removes it.
pub struct CallIntent {
    asks: Arc<VaultAsks>,
    id: Uuid,
    seat: SessionSlot,
}

impl Drop for CallIntent {
    fn drop(&mut self) {
        self.asks.registry.lock().intents.remove(&self.id);
    }
}

/// Every vault call currently held, in the registry the host reads.
pub struct VaultAsks {
    registry: Mutex<Registry>,
    /// The live session handle the host swaps on a `[vault]` reload; a read
    /// stamps a draft from it rather than from the park-time state.
    session: Arc<RwLock<Option<Arc<VaultSession>>>>,
    emit: Arc<dyn VaultEmit>,
    sink: Arc<dyn AskSink>,
}

impl VaultAsks {
    pub fn new(
        session: Arc<RwLock<Option<Arc<VaultSession>>>>,
        emit: Arc<dyn VaultEmit>,
        sink: Arc<dyn AskSink>,
    ) -> Self {
        Self {
            registry: Mutex::new(Registry { parked: HashMap::new(), intents: HashMap::new() }),
            session,
            emit,
            sink,
        }
    }

    /// Begin a call's intent for `caller`: from here its cards ride the
    /// returned token, and a teardown sweep of the seat removes it so the
    /// call cannot park a card for a slot that is gone.
    pub fn begin(self: &Arc<Self>, caller: &SessionSlot) -> CallIntent {
        let id = Uuid::new_v4();
        self.registry.lock().intents.insert(id, caller.clone());
        CallIntent { asks: Arc::clone(self), id, seat: caller.clone() }
    }

    /// Whether a begun call's intent is still live for its seat.
    pub fn intent_live(&self, intent: &CallIntent) -> bool {
        let registry = self.registry.lock();
        Self::intent_live_locked(&registry, intent, &intent.seat)
    }

    /// Whether `intent` is live for `caller`, under a registry lock the
    /// caller already holds: the intent must exist for the seat it names and
    /// that seat must be the one registering.
    fn intent_live_locked(registry: &Registry, intent: &CallIntent, caller: &SessionSlot) -> bool {
        &intent.seat == caller && registry.intents.get(&intent.id) == Some(&intent.seat)
    }

    /// Hold a vault call under the registry lock and hand back its id plus the
    /// receiver the caller awaits. Addressed to `caller`, so the card surfaces
    /// in the session that will read the reply rather than in whichever session
    /// is focused. `needs_unlock` is the live session state at park time, used
    /// only for the announcement; every later read restamps it.
    ///
    /// **Insert and announce happen under the registry lock**, so a racing
    /// restamp or teardown sweep cannot land before the park-time frame: a
    /// later frame from the same lock order always wins.
    fn park_single_locked(
        &self,
        registry: &mut Registry,
        caller: &SessionSlot,
        draft: VaultDraft,
        needs_unlock: bool,
    ) -> (Uuid, tokio::sync::oneshot::Receiver<VaultAskAnswer>) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let id = draft.id;
        let stamped = draft.clone().with_unlock_state(needs_unlock);
        registry.parked.insert(
            id,
            ParkedVaultAsk {
                seat: caller.clone(),
                draft: ParkedDraft::Single(draft),
                sender: Some(sender),
                stamped: needs_unlock,
            },
        );
        tracing::debug!(
            event_name = "vault_ask_parked",
            seat = ?caller,
            id = %id,
            "a vault call is parked until the person answers it"
        );
        // Delivered to whoever is attached; the emit's report on whether an
        // answering subscriber took it no longer decides the call. It stays
        // parked until the person answers or the session goes, and a client
        // that attaches later reads it from `pending_asks`.
        let _ = self
            .emit
            .emit(VaultUpdate::AskPending { key: caller.clone(), draft: Box::new(stamped) });
        self.sink.note(caller, PendingInteractionKind::Vault);
        (id, receiver)
    }

    /// The batch counterpart of [`Self::park_single_locked`], under the same
    /// lock and with the same announcement order.
    fn park_batch_locked(
        &self,
        registry: &mut Registry,
        caller: &SessionSlot,
        draft: VaultBatchDraft,
        needs_unlock: bool,
    ) -> (Uuid, tokio::sync::oneshot::Receiver<VaultAskAnswer>) {
        let (sender, receiver) = tokio::sync::oneshot::channel();
        let id = draft.id;
        let stamped = draft.clone().with_unlock_state(needs_unlock);
        registry.parked.insert(
            id,
            ParkedVaultAsk {
                seat: caller.clone(),
                draft: ParkedDraft::Batch(draft),
                sender: Some(sender),
                stamped: needs_unlock,
            },
        );
        tracing::debug!(
            event_name = "vault_ask_parked",
            seat = ?caller,
            id = %id,
            "a vault batch is parked until the person answers it"
        );
        let _ = self
            .emit
            .emit(VaultUpdate::BatchAskPending { key: caller.clone(), draft: Box::new(stamped) });
        self.sink.note(caller, PendingInteractionKind::Vault);
        (id, receiver)
    }

    /// Hold a vault call and hand back its id plus the receiver the caller
    /// awaits. A caller that needs the teardown guard registers through
    /// [`Self::register_intent`] instead.
    pub fn register(
        &self,
        caller: &SessionSlot,
        draft: VaultDraft,
        needs_unlock: bool,
    ) -> (Uuid, tokio::sync::oneshot::Receiver<VaultAskAnswer>) {
        let mut registry = self.registry.lock();
        self.park_single_locked(&mut registry, caller, draft, needs_unlock)
    }

    /// Hold a vault call only while its intent is live for `caller`; `None`
    /// when the seat's teardown swept the intent (or the intent belongs to
    /// another seat), so nothing is parked, announced or noted.
    pub fn register_intent(
        &self,
        intent: &CallIntent,
        caller: &SessionSlot,
        draft: VaultDraft,
        needs_unlock: bool,
    ) -> Option<(Uuid, tokio::sync::oneshot::Receiver<VaultAskAnswer>)> {
        let mut registry = self.registry.lock();
        if !Self::intent_live_locked(&registry, intent, caller) {
            return None;
        }
        Some(self.park_single_locked(&mut registry, caller, draft, needs_unlock))
    }

    /// Hold a batch of vault calls under one card and hand back its id plus the
    /// receiver the caller awaits. The same lifecycle as a single call: one entry
    /// in the registry, one announcement, one ending.
    pub fn register_batch(
        &self,
        caller: &SessionSlot,
        draft: VaultBatchDraft,
        needs_unlock: bool,
    ) -> (Uuid, tokio::sync::oneshot::Receiver<VaultAskAnswer>) {
        let mut registry = self.registry.lock();
        self.park_batch_locked(&mut registry, caller, draft, needs_unlock)
    }

    /// The batch counterpart of [`Self::register_intent`]: `None` when the
    /// intent is not live for `caller`, parking and announcing nothing.
    pub fn register_batch_intent(
        &self,
        intent: &CallIntent,
        caller: &SessionSlot,
        draft: VaultBatchDraft,
        needs_unlock: bool,
    ) -> Option<(Uuid, tokio::sync::oneshot::Receiver<VaultAskAnswer>)> {
        let mut registry = self.registry.lock();
        if !Self::intent_live_locked(&registry, intent, caller) {
            return None;
        }
        Some(self.park_batch_locked(&mut registry, caller, draft, needs_unlock))
    }

    /// Whether a vault call with this id is still registered to `caller`,
    /// without removing it - the read the dispatch guard makes first.
    pub fn is_waiting(&self, id: Uuid, caller: &SessionSlot) -> bool {
        self.registry.lock().parked.get(&id).is_some_and(|held| &held.seat == caller)
    }

    /// Answer a held vault call, returning whether one was waiting for THIS
    /// caller. True exactly once, for the entry that was there; a call held
    /// for another session is refused rather than answered.
    ///
    /// **The entry leaves with the answer.** Taking the sender and leaving
    /// the entry in place let the session's abandonment sweep run between
    /// this answer and the handler's own settle: the sweep removed the entry
    /// and emitted `Abandoned` while the approved operation went on to run.
    /// The id is spent here, and the ending is emitted here, so exactly one
    /// ending crosses for it - the answer's, or `Abandoned` when the
    /// handler's receiver was already gone.
    pub fn resolve(&self, id: Uuid, caller: &SessionSlot, answer: VaultAskAnswer) -> bool {
        let mut registry = self.registry.lock();
        if !registry.parked.get(&id).is_some_and(|held| &held.seat == caller) {
            drop(registry);
            tracing::debug!(
                event_name = "vault_ask_answer_refused",
                seat = ?caller,
                id = %id,
                "a vault answer arrived for a call that is no longer waiting"
            );
            return false;
        }
        let Some(held) = registry.parked.remove(&id) else { return false };
        drop(registry);
        let ending = ending_of(&answer);
        let delivered = match held.sender {
            Some(sender) => sender.send(answer).is_ok(),
            None => false,
        };
        let ending = if delivered { ending } else { VaultAskEnding::Abandoned };
        // **The event name follows the ending.** An answer whose receiver
        // was gone did not land, so its record is an abandonment, never a
        // resolution - the same rule `settle` follows.
        if delivered {
            tracing::debug!(
                event_name = "vault_ask_resolved",
                seat = ?held.seat,
                id = %id,
                ending = ending_name(ending),
                "a vault call left the registry with its answer"
            );
        } else {
            tracing::debug!(
                event_name = "vault_ask_abandoned",
                seat = ?held.seat,
                id = %id,
                ending = ending_name(ending),
                "a vault call was abandoned when its answer could not be delivered"
            );
        }
        let _ = self.emit.emit(VaultUpdate::AskResolved { key: held.seat.clone(), id, ending });
        self.sink.resolve(&held.seat, id);
        true
    }

    /// End a call that was never answered: remove the entry and emit the
    /// ending every view reads. **The answer path does not come here** -
    /// [`Self::resolve`] takes the entry and emits its own ending - so this
    /// is the abandonment sweep's and the drop guard's, and a call whose
    /// answer already landed finds nothing. Idempotent: only the first
    /// reaches an entry.
    pub fn settle(&self, id: Uuid, caller: &SessionSlot, ending: VaultAskEnding) -> bool {
        let mut registry = self.registry.lock();
        if !registry.parked.get(&id).is_some_and(|held| &held.seat == caller) {
            return false;
        }
        let Some(held) = registry.parked.remove(&id) else { return false };
        drop(registry);
        let seat = held.seat;
        // The sweep and the drop guard are the only callers that reach an
        // entry: `resolve` takes it and sends the answer before the answer
        // path's own clean-up runs, so that clean-up finds nothing here.
        // **The event name follows the ending, here and in `resolve`**: an
        // abandoned ending is always `vault_ask_abandoned`, every other
        // ending `vault_ask_resolved`.
        if matches!(ending, VaultAskEnding::Abandoned) {
            tracing::debug!(
                event_name = "vault_ask_abandoned",
                seat = ?seat,
                id = %id,
                ending = ending_name(ending),
                "a vault call was abandoned without an answer"
            );
        } else {
            tracing::debug!(
                event_name = "vault_ask_resolved",
                seat = ?seat,
                id = %id,
                ending = ending_name(ending),
                "a vault call was resolved with its answer's ending"
            );
        }
        let _ = self.emit.emit(VaultUpdate::AskResolved { key: seat.clone(), id, ending });
        self.sink.resolve(&seat, id);
        true
    }

    /// End every vault call `slot` still holds as abandoned, and sweep the
    /// seat's live call intents so no call begun before the teardown can park
    /// a card for it afterwards.
    ///
    /// **A parked call outlives its own future.** The blocked MCP handler's
    /// future is dropped when the session's task goes, but a detached control
    /// task is not aborted by the client's disconnect, so the registry sweep
    /// is what tells every other view the dock is over.
    pub fn abandon(&self, slot: &SessionSlot) {
        let ids: Vec<Uuid> = {
            let mut registry = self.registry.lock();
            registry.intents.retain(|_, seat| seat != slot);
            registry
                .parked
                .iter()
                .filter(|(_, held)| &held.seat == slot)
                .map(|(id, _)| *id)
                .collect()
        };
        for id in ids {
            self.settle(id, slot, VaultAskEnding::Abandoned);
        }
    }

    /// Re-stamp every call still parked after the shared session's lock state
    /// changed, stamped from the live session: each is now an ordinary approve
    /// card when it is unlocked, and asks for the password again when it is
    /// locked. Only a card whose stamp actually changed is pushed again; an
    /// unchanged lock state emits nothing. A fold that already holds that id
    /// merges the restamped frame in place instead of ignoring it. The
    /// answered call is already settled and gone from the registry.
    pub fn rebase(&self) {
        // Sent under the registry lock: a settle that raced this read would
        // otherwise let a restamp overtake its own resolution and re-park a
        // card the reader already answered.
        let mut registry = self.registry.lock();
        let needs_unlock = self.needs_unlock();
        for held in registry.parked.values_mut() {
            if held.stamped == needs_unlock {
                continue;
            }
            held.draft.emit_pending(self.emit.as_ref(), held.seat.clone(), needs_unlock);
            held.stamped = needs_unlock;
        }
    }

    /// List a call as held without a sender, for a host's fixture: the ask
    /// is drawn and counted, and answering it is the test's own business.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed(&self, seat: &SessionSlot, draft: VaultDraft) {
        self.registry.lock().parked.insert(
            draft.id,
            ParkedVaultAsk {
                seat: seat.clone(),
                draft: ParkedDraft::Single(draft),
                sender: None,
                stamped: false,
            },
        );
    }

    /// List a batch as held without a sender, the batch counterpart of
    /// [`Self::seed`].
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_batch(&self, seat: &SessionSlot, draft: VaultBatchDraft) {
        self.registry.lock().parked.insert(
            draft.id,
            ParkedVaultAsk {
                seat: seat.clone(),
                draft: ParkedDraft::Batch(draft),
                sender: None,
                stamped: false,
            },
        );
    }

    /// Whether the live session has locked.
    fn needs_unlock(&self) -> bool {
        self.session.read().as_ref().is_some_and(|session| session.is_locked())
    }

    /// Every held vault call this seat owns, stamped with the live session's
    /// lock state. A `HashMap` keeps no arrival order to offer, the same
    /// exception the settings writes already have.
    fn held_asks(&self, slot: &SessionSlot) -> Vec<Ask> {
        let registry = self.registry.lock();
        let needs_unlock = self.needs_unlock();
        registry
            .parked
            .values()
            .filter(|held| &held.seat == slot)
            .map(|held| Ask {
                id: held.draft.id(),
                kind: PendingInteractionKind::Vault,
                payload: held.draft.clone().with_unlock_state(needs_unlock).pending_ask(),
            })
            .collect()
    }
}

impl AskSource for VaultAsks {
    fn asks(&self, seat: &SessionSlot) -> Vec<Ask> {
        self.held_asks(seat)
    }

    fn held(&self, seat: &SessionSlot) -> Vec<(PendingInteractionKind, usize)> {
        // Counts only: the lock state is needed to stamp a card a view draws,
        // not to count one, so the needs-you read never touches the session.
        let count = self.registry.lock().parked.values().filter(|held| &held.seat == seat).count();
        vec![(PendingInteractionKind::Vault, count)]
    }

    fn kinds(&self) -> &'static [PendingInteractionKind] {
        const KINDS: &[PendingInteractionKind] = &[PendingInteractionKind::Vault];
        KINDS
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::vault::VaultConfig;
    use crate::vault::crypto;
    use crate::vault::session::{
        TestEmit, test_install_unlocked, test_keys_present, test_session, test_set_last_used,
    };
    use forge_primitives::vault::{VaultAskDecision, VaultBatchItem, VaultTool};

    #[derive(Default)]
    struct TestSink {
        noted: Mutex<Vec<(SessionSlot, PendingInteractionKind)>>,
        resolved: Mutex<Vec<(SessionSlot, Uuid)>>,
    }

    /// A tracing writer the test can read back, the same one the reveal
    /// module's tests use.
    #[derive(Clone, Default)]
    struct LogCapture(std::sync::Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for LogCapture {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    impl<'a> tracing_subscriber::fmt::MakeWriter<'a> for LogCapture {
        type Writer = Self;
        fn make_writer(&'a self) -> Self::Writer {
            self.clone()
        }
    }

    fn approve() -> VaultAskAnswer {
        VaultAskAnswer {
            decision: VaultAskDecision::Approve,
            master_password: None,
            two_factor: None,
            released: None,
        }
    }

    impl AskSink for TestSink {
        fn note(&self, seat: &SessionSlot, kind: PendingInteractionKind) {
            self.noted.lock().push((seat.clone(), kind));
        }

        fn resolve(&self, seat: &SessionSlot, id: Uuid) {
            self.resolved.lock().push((seat.clone(), id));
        }
    }

    fn caller() -> SessionSlot {
        SessionSlot::orchestrator("Default", "forge")
    }

    fn a_draft() -> VaultDraft {
        VaultDraft::new(VaultTool::Get, "read the password for 'bank'")
    }

    fn a_batch_draft() -> VaultBatchDraft {
        VaultBatchDraft::new(vec![
            VaultBatchItem::from_draft(&a_draft()),
            VaultBatchItem::from_draft(&VaultDraft::new(
                VaultTool::Trash,
                "move 'bank' to the trash",
            )),
        ])
    }

    fn a_session() -> Arc<VaultSession> {
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        Arc::new(test_session(&config, None, "test").expect("a session"))
    }

    fn unlocked(session: &VaultSession) {
        test_install_unlocked(
            session,
            crypto::Unlocked {
                user_key: crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
    }

    fn harness() -> (Arc<VaultAsks>, Arc<TestEmit>, Arc<TestSink>) {
        harness_with(std::sync::Arc::new(TestEmit::default()), None)
    }

    fn harness_with(
        emit: Arc<TestEmit>,
        session: Option<Arc<VaultSession>>,
    ) -> (Arc<VaultAsks>, Arc<TestEmit>, Arc<TestSink>) {
        let sink = Arc::new(TestSink::default());
        let handle = Arc::new(RwLock::new(session));
        let asks = Arc::new(VaultAsks::new(handle, emit.clone(), sink.clone()));
        (asks, emit, sink)
    }

    /// **The answer path spends the id atomically.** Taking the sender and
    /// leaving the entry let an abandon between the answer and the handler's
    /// settle remove it and emit Abandoned while the approved operation ran.
    /// The ending must be the answer's, exactly once, and a sweep after the
    /// answer must find nothing to abandon.
    #[tokio::test]
    async fn a_resolved_call_cannot_be_abandoned_and_ends_approved_once() {
        let (asks, emit, sink) = harness();
        let seat = caller();
        let (id, receiver) = asks.register(&seat, a_draft(), false);
        emit.take();

        let answer = VaultAskAnswer {
            decision: VaultAskDecision::Approve,
            master_password: None,
            two_factor: None,
            released: None,
        };
        assert!(asks.resolve(id, &seat, answer));
        // The handler holds the approval now; the session's sweep runs
        // before the handler reaches its own settle.
        asks.abandon(&seat);

        let got = receiver.await.expect("the handler received the answer");
        assert!(matches!(got.decision, VaultAskDecision::Approve));
        assert!(!asks.is_waiting(id, &seat), "the id is spent at the answer");
        assert!(
            !asks.resolve(
                id,
                &seat,
                VaultAskAnswer {
                    decision: VaultAskDecision::Decline,
                    master_password: None,
                    two_factor: None,
                    released: None,
                }
            ),
            "a second answer finds nothing"
        );

        let updates = emit.take();
        let endings: Vec<VaultAskEnding> = updates
            .iter()
            .filter_map(|update| match update {
                VaultUpdate::AskResolved { id: ended, ending, .. } if *ended == id => Some(*ending),
                _ => None,
            })
            .collect();
        assert_eq!(endings, vec![VaultAskEnding::Approved], "one ending, the answer's");
        assert_eq!(
            sink.resolved.lock().iter().filter(|(_, ended)| *ended == id).count(),
            1,
            "the host's numbering hears the ending once",
        );
    }

    /// The prompt is addressed to the session that asked, never the orchestrator,
    /// and the ask is reported to the host's own numbering.
    #[test]
    fn a_call_is_addressed_to_the_session_that_asked() {
        let (asks, emit, sink) = harness();
        let asked = SessionSlot::thread("Default", "forge", "vault-thread");
        let _held = asks.register(&asked, a_draft(), false);

        let announced = emit.take();
        match announced.first().expect("the card is announced") {
            VaultUpdate::AskPending { key, .. } => {
                assert_eq!(key, &asked, "the call is addressed to the thread that asked");
            }
            other => panic!("the registration announced something else: {other:?}"),
        }
        assert_eq!(
            sink.noted.lock().as_slice(),
            [(asked.clone(), PendingInteractionKind::Vault)],
            "the host is told one vault ask arrived",
        );
    }

    /// **A needs-you read does not touch the session.** The ledger walks
    /// `AskSource::held`, which counts what is parked; `asks` builds the
    /// payloads and stamps each from the live session, and
    /// `VaultSession::is_locked` runs the idle check - so a
    /// `pending_interaction` read on a long-idle unlock would lock the vault
    /// just by asking whether anything was waiting.
    ///
    /// Mutant: make `held` delegate to `held_asks` and this reddens.
    #[test]
    fn the_held_read_does_not_lock_an_idle_session() {
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: Some(1),
        };
        let session = Arc::new(test_session(&config, None, "test").expect("a session"));
        unlocked(&session);
        test_set_last_used(
            &session,
            std::time::SystemTime::now() - std::time::Duration::from_secs(120),
        );
        let (asks, _emit, _sink) =
            harness_with(std::sync::Arc::new(TestEmit::default()), Some(Arc::clone(&session)));
        let seat = caller();
        let _held = asks.register(&seat, a_draft(), false);

        assert_eq!(
            AskSource::held(asks.as_ref(), &seat),
            [(PendingInteractionKind::Vault, 1)],
            "the count sees the parked call",
        );
        assert!(
            test_keys_present(&session),
            "a needs-you count must not run the idle check and lock the vault",
        );

        let _ = AskSource::asks(asks.as_ref(), &seat);
        assert!(
            !test_keys_present(&session),
            "and the payload read is what stamps the card and runs the check",
        );
    }

    /// The record read a client takes on reconnect carries the held call, and
    /// the lock state it carries is the live session's, not the one stamped
    /// when it parked.
    #[test]
    fn the_record_read_restamps_the_lock_state() {
        let session = a_session();
        let (asks, _emit, _sink) =
            harness_with(std::sync::Arc::new(TestEmit::default()), Some(Arc::clone(&session)));
        let draft = a_draft();
        let (id, _held) = asks.register(&caller(), draft, true);

        unlocked(&session);
        let held = asks.asks(&caller());
        assert!(
            held.iter().any(|ask| {
                matches!(&ask.payload, PendingAsk::Vault(draft) if draft.id == id && !draft.needs_unlock)
            }),
            "the live session state wins over the park-time stamp",
        );
        assert!(asks.asks(&SessionSlot::orchestrator("Other", "project")).is_empty());
    }

    /// The record read a client takes on reconnect carries the held vault
    /// call, which is what the dock draws; the registry is not a live-only
    /// channel.
    #[test]
    fn the_record_read_reports_the_held_call() {
        let (asks, _emit, _sink) = harness();
        let (id, _held) = asks.register(&caller(), a_draft(), false);
        assert!(
            asks.asks(&caller())
                .iter()
                .any(|ask| matches!(&ask.payload, PendingAsk::Vault(draft) if draft.id == id)),
            "the record read carries the held vault call",
        );
        assert!(asks.asks(&SessionSlot::orchestrator("Other", "project")).is_empty());
    }

    /// Two calls parked on a locked session: when the first unlocks it, the
    /// second's next read is an ordinary approve card and never asks for the
    /// password again.
    #[test]
    fn a_second_parked_call_rebases_when_the_first_unlocks() {
        let session = a_session();
        let (asks, _emit, _sink) =
            harness_with(std::sync::Arc::new(TestEmit::default()), Some(Arc::clone(&session)));
        let (first, _held_first) = asks.register(&caller(), a_draft(), true);
        let (second, _held_second) = asks.register(&caller(), a_draft(), true);

        let locked = asks.asks(&caller());
        assert_eq!(locked.len(), 2);
        assert!(
            locked
                .iter()
                .all(|ask| matches!(&ask.payload, PendingAsk::Vault(draft) if draft.needs_unlock)),
            "both cards start locked",
        );

        unlocked(&session);
        let rebased = asks.asks(&caller());
        assert_eq!(rebased.len(), 2);
        assert!(
            rebased
                .iter()
                .all(|ask| matches!(&ask.payload, PendingAsk::Vault(draft) if !draft.needs_unlock)),
            "the live session state re-bases every other card",
        );
        for id in [first, second] {
            assert!(
                rebased.iter().any(|ask| {
                    matches!(&ask.payload, PendingAsk::Vault(draft) if draft.id == id)
                }),
                "the re-base keeps the call's identity",
            );
        }
    }

    /// One call's unlock pushes a restamped frame for every card still parked,
    /// which is what lets a dock that already drew them stop asking.
    #[test]
    fn unlocking_pushes_a_restamped_frame_for_the_other_cards() {
        let session = a_session();
        unlocked(&session);
        let (asks, emit, _sink) =
            harness_with(std::sync::Arc::new(TestEmit::default()), Some(Arc::clone(&session)));
        let seat = caller();
        let (answered, _held) = asks.register(&seat, a_draft(), true);
        let (other, _other_held) = asks.register(&seat, a_draft(), true);
        emit.take();

        asks.settle(answered, &seat, VaultAskEnding::Approved);
        emit.take();
        asks.rebase();

        let mut seen = Vec::new();
        for update in emit.take() {
            if let VaultUpdate::AskPending { draft, .. } = update {
                seen.push(draft);
            }
        }
        assert_eq!(seen.len(), 1, "only the card still parked is pushed");
        assert_eq!(seen[0].id, other);
        assert!(!seen[0].needs_unlock, "the unlock is stamped on the pushed draft");
    }

    /// A re-lock stamps every parked card as needing the password again, which
    /// is what makes a refresh failure reach the cards still waiting.
    #[test]
    fn a_relock_pushes_a_restamped_frame() {
        let session = a_session();
        unlocked(&session);
        let (asks, emit, _sink) =
            harness_with(std::sync::Arc::new(TestEmit::default()), Some(Arc::clone(&session)));
        let (id, _held) = asks.register(&caller(), a_draft(), false);
        emit.take();

        session.lock();
        asks.rebase();

        let mut seen = Vec::new();
        for update in emit.take() {
            if let VaultUpdate::AskPending { draft, .. } = update {
                seen.push(draft);
            }
        }
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].id, id);
        assert!(seen[0].needs_unlock, "the re-lock is stamped on the pushed draft");
    }

    /// An approval resolves the waiter and a decline resolves it too; a second
    /// answer for the same id is refused rather than silently taken.
    #[test]
    fn an_answer_resolves_the_waiter_exactly_once() {
        let (asks, _emit, _sink) = harness();
        let draft = a_draft();
        let (id, mut held) = asks.register(&caller(), draft, false);

        assert!(asks.is_waiting(id, &caller()));
        let answer = VaultAskAnswer {
            decision: VaultAskDecision::Approve,
            master_password: None,
            two_factor: None,
            released: None,
        };
        assert!(asks.resolve(id, &caller(), answer.clone()));
        assert_eq!(held.try_recv(), Ok(answer), "the approval reaches the blocked caller");
        assert!(
            !asks.resolve(
                id,
                &caller(),
                VaultAskAnswer {
                    decision: VaultAskDecision::Decline,
                    master_password: None,
                    two_factor: None,
                    released: None,
                }
            ),
            "one answer only",
        );
        // **The answer path settled it**: a later settle finds no entry,
        // which is what keeps an abandonment sweep from racing the answered
        // call.
        assert!(!asks.settle(id, &caller(), VaultAskEnding::Approved));
        assert!(!asks.is_waiting(id, &caller()));
    }

    /// A call held for this seat is not another seat's to answer.
    #[test]
    fn another_seat_cannot_answer_this_call() {
        let (asks, _emit, _sink) = harness();
        let (id, _held) = asks.register(&caller(), a_draft(), false);
        let elsewhere = SessionSlot::thread("Default", "forge", "someone-else");

        assert!(!asks.resolve(
            id,
            &elsewhere,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: None,
            }
        ));
        assert!(asks.is_waiting(id, &caller()), "the call is still the asker's");
    }

    /// **A call with no UI to answer it waits for one.** The registry keeps
    /// it, and the answer a later client gives releases the parked caller -
    /// no raise-time check drops the call.
    #[tokio::test(start_paused = true)]
    async fn a_call_with_no_ui_to_answer_it_waits_for_one() {
        let (asks, _emit, _sink) = harness_with(std::sync::Arc::new(TestEmit::refusing()), None);

        let (id, held) = asks.register(&caller(), a_draft(), false);

        tokio::time::advance(std::time::Duration::from_secs(24 * 60 * 60)).await;
        assert_eq!(asks.asks(&caller()).len(), 1, "the call stays parked with no UI");
        assert!(
            asks.resolve(
                id,
                &caller(),
                VaultAskAnswer {
                    decision: VaultAskDecision::Approve,
                    master_password: None,
                    two_factor: None,
                    released: None,
                }
            ),
            "the later answer lands",
        );
        assert!(held.await.is_ok(), "and releases the parked caller");
    }

    /// A session going away ends every call it holds.
    #[test]
    fn a_session_teardown_abandons_the_calls_it_holds() {
        let (asks, emit, sink) = harness();
        let (id, mut held) = asks.register(&caller(), a_draft(), false);

        asks.abandon(&caller());

        assert!(asks.asks(&caller()).is_empty(), "the teardown leaves nothing parked");
        assert!(held.try_recv().is_err(), "the blocked caller is released as abandoned");
        let endings: Vec<(Uuid, VaultAskEnding)> = emit
            .take()
            .into_iter()
            .filter_map(|update| match update {
                VaultUpdate::AskResolved { id, ending, .. } => Some((id, ending)),
                _ => None,
            })
            .collect();
        assert_eq!(endings, vec![(id, VaultAskEnding::Abandoned)]);
        assert_eq!(
            sink.resolved.lock().as_slice(),
            [(caller(), id)],
            "the host is told the ask settled",
        );
    }

    /// **Every step of a held call's life leaves a record.** In the
    /// 2026-12-01 incident the commands were in the log -
    /// `command_dispatched` recorded all three answers - but the ask
    /// registry's own steps were not, so the stall and the settle could not
    /// be read from the ask's side. Each record names the seat, the id, and
    /// the ending where there is one. (The record for an answer to a call
    /// that was never waiting is the registry's race; the pre-dispatch guard
    /// is workspace-side and stays unlogged here.)
    #[test]
    fn every_lifecycle_step_is_logged_with_its_seat_and_id() {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let (asks, _emit, _sink) = harness();
        let seat = caller();
        let (answered, _held) = asks.register(&seat, a_draft(), false);
        assert!(asks.resolve(answered, &seat, approve()));
        // A late or repeated answer for the spent id finds nothing waiting.
        assert!(!asks.resolve(answered, &seat, approve()), "the id is spent");
        let (abandoned, _held) = asks.register(&seat, a_draft(), false);
        asks.abandon(&seat);

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        // One record per step, read line by line: a duplicate emission and a
        // missing field must both fail, which a substring read cannot catch.
        let lines: Vec<&str> = log.lines().collect();
        let events = |name: &str| -> Vec<&str> {
            lines.iter().copied().filter(|line| line.contains(name)).collect()
        };

        // Two calls were parked - the answered one and the swept one.
        let parked = events("vault_ask_parked");
        assert_eq!(parked.len(), 2, "one parked record per call: {log}");

        let resolved = events("vault_ask_resolved");
        assert_eq!(resolved.len(), 1, "one resolved record, never a duplicate: {log}");
        let answered_id = answered.to_string();
        let resolved_line = resolved[0];
        assert!(
            resolved_line.contains(&answered_id),
            "the resolved record names the answered id: {log}"
        );
        assert!(
            resolved_line.contains("ending=\"approved\""),
            "the resolved record's ending is exactly approved: {resolved_line:?}"
        );

        let refused = events("vault_ask_answer_refused");
        assert_eq!(refused.len(), 1, "the spent id's answer is refused once: {log}");
        assert!(refused[0].contains(&answered_id), "the refusal names the spent id: {log}");

        let abandoned_events = events("vault_ask_abandoned");
        assert_eq!(abandoned_events.len(), 1, "one abandoned record: {log}");
        let abandoned_id = abandoned.to_string();
        let abandoned_line = abandoned_events[0];
        assert!(abandoned_line.contains(&abandoned_id), "the abandoned record names its id: {log}");
        assert!(
            abandoned_line.contains("ending=\"abandoned\""),
            "the abandoned record's ending is exactly abandoned: {abandoned_line:?}"
        );

        // **The whole seat on every record, not the org alone**: a record
        // that dropped the project or the label must fail.
        let expected_seat = format!("{seat:?}");
        let every: Vec<&str> =
            parked.iter().copied().chain(resolved).chain(refused).chain(abandoned_events).collect();
        for line in every {
            assert!(
                line.contains(&expected_seat),
                "every record names the full seat ({expected_seat}): {line}"
            );
        }
    }

    /// **An answer whose receiver is gone did not land.** Its record is an
    /// abandonment, never a resolution: the event name follows the ending,
    /// so a log reader cannot see `vault_ask_resolved` for a call that was
    /// abandoned.
    #[test]
    fn an_undelivered_answer_is_recorded_as_abandoned() {
        let capture = LogCapture::default();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(capture.clone())
            .with_ansi(false)
            .with_max_level(tracing::Level::DEBUG)
            .finish();
        let _guard = tracing::subscriber::set_default(subscriber);

        let (asks, _emit, _sink) = harness();
        let seat = caller();
        let (id, held) = asks.register(&seat, a_draft(), false);
        // The blocked handler's future is gone: the answer cannot land.
        drop(held);
        assert!(asks.resolve(id, &seat, approve()));

        let log = String::from_utf8_lossy(&capture.0.lock()).into_owned();
        assert!(log.contains("vault_ask_abandoned"), "the step is an abandonment: {log}");
        assert!(
            !log.contains("vault_ask_resolved"),
            "a failed delivery is never a resolution: {log}"
        );
        assert!(log.contains("ending=\"abandoned\""), "the ending is named: {log}");
    }

    /// **A batch's answer spends the id atomically**, the same lifecycle as a
    /// single call: one ending, the answer's, and a sweep after the answer
    /// finds nothing to abandon.
    #[tokio::test]
    async fn a_batch_resolves_once_and_cannot_be_abandoned() {
        let (asks, emit, sink) = harness();
        let seat = caller();
        let (id, receiver) = asks.register_batch(&seat, a_batch_draft(), false);
        emit.take();

        assert!(asks.resolve(id, &seat, approve()));
        asks.abandon(&seat);

        let got = receiver.await.expect("the handler received the answer");
        assert!(matches!(got.decision, VaultAskDecision::Approve));
        assert!(!asks.is_waiting(id, &seat), "the id is spent at the answer");
        assert!(!asks.resolve(id, &seat, approve()), "a second answer finds nothing");

        let updates = emit.take();
        let endings: Vec<VaultAskEnding> = updates
            .iter()
            .filter_map(|update| match update {
                VaultUpdate::AskResolved { id: ended, ending, .. } if *ended == id => Some(*ending),
                _ => None,
            })
            .collect();
        assert_eq!(endings, vec![VaultAskEnding::Approved], "one ending, the answer's");
        assert_eq!(
            sink.resolved.lock().iter().filter(|(_, ended)| *ended == id).count(),
            1,
            "the host's numbering hears the ending once",
        );
    }

    /// A session going away ends the batch it holds, exactly as it ends a
    /// single call.
    #[test]
    fn a_session_teardown_abandons_a_parked_batch() {
        let (asks, emit, sink) = harness();
        let (id, mut held) = asks.register_batch(&caller(), a_batch_draft(), false);

        asks.abandon(&caller());

        assert!(asks.asks(&caller()).is_empty(), "the teardown leaves nothing parked");
        assert!(held.try_recv().is_err(), "the blocked caller is released as abandoned");
        let endings: Vec<(Uuid, VaultAskEnding)> = emit
            .take()
            .into_iter()
            .filter_map(|update| match update {
                VaultUpdate::AskResolved { id, ending, .. } => Some((id, ending)),
                _ => None,
            })
            .collect();
        assert_eq!(endings, vec![(id, VaultAskEnding::Abandoned)]);
        assert_eq!(
            sink.resolved.lock().as_slice(),
            [(caller(), id)],
            "the host is told the ask settled",
        );
    }

    /// A live intent parks and announces its card; a teardown of the seat
    /// sweeps the intent, and registering through a swept intent parks
    /// nothing, announces nothing and notes nothing.
    #[test]
    fn a_swept_intent_parks_nothing_and_announces_nothing() {
        let (asks, emit, sink) = harness();
        let seat = caller();
        let single = asks.begin(&seat);
        assert!(asks.intent_live(&single));
        assert!(asks.register_intent(&single, &seat, a_draft(), false).is_some());
        assert_eq!(asks.asks(&seat).len(), 1, "the live intent parks its card");
        assert_eq!(sink.noted.lock().len(), 1, "the live intent notes the ask");

        let batch = asks.begin(&seat);
        assert!(
            asks.register_batch_intent(&batch, &seat, a_batch_draft(), false).is_some(),
            "a live intent parks its batch"
        );
        assert_eq!(asks.asks(&seat).len(), 2);

        let swept = asks.begin(&seat);
        assert!(asks.intent_live(&swept));
        asks.abandon(&seat);
        assert!(!asks.intent_live(&swept), "the teardown swept the seat's intent");
        emit.take();
        sink.noted.lock().clear();

        assert!(
            asks.register_intent(&swept, &seat, a_draft(), false).is_none(),
            "a swept intent refuses to park a card"
        );
        assert!(
            asks.register_batch_intent(&swept, &seat, a_batch_draft(), false).is_none(),
            "a swept intent refuses to park a batch"
        );
        assert!(asks.asks(&seat).is_empty(), "nothing was parked");
        assert!(emit.take().is_empty(), "nothing was announced");
        assert!(sink.noted.lock().is_empty(), "the host heard nothing");
    }

    /// A teardown sweeps only the torn-down seat's intent; another seat's
    /// intent stays live and parks for its own seat alone.
    #[test]
    fn another_seats_intent_survives_a_teardown() {
        let (asks, _emit, _sink) = harness();
        let swept = caller();
        let other = SessionSlot::thread("Default", "forge", "other-seat");
        let swept_intent = asks.begin(&swept);
        let other_intent = asks.begin(&other);
        asks.abandon(&swept);
        assert!(!asks.intent_live(&swept_intent), "the swept seat's intent is gone");
        assert!(asks.intent_live(&other_intent), "another seat's intent is its own");
        assert!(
            asks.register_intent(&other_intent, &swept, a_draft(), false).is_none(),
            "an intent parks only for the seat it was begun for"
        );
        assert!(
            asks.register_intent(&other_intent, &other, a_draft(), false).is_some(),
            "the other seat still parks through its live intent"
        );
        assert_eq!(asks.asks(&other).len(), 1);
        assert!(asks.asks(&swept).is_empty(), "the torn-down seat parks nothing");
    }

    /// Dropping the intent token removes it from the registry.
    #[test]
    fn dropping_the_intent_removes_it() {
        let (asks, _emit, _sink) = harness();
        let intent = asks.begin(&caller());
        assert_eq!(asks.registry.lock().intents.len(), 1);
        assert!(asks.intent_live(&intent));
        drop(intent);
        assert!(asks.registry.lock().intents.is_empty(), "dropping the intent removes it");
    }

    /// The batch prompt is addressed to the session that asked, and the
    /// announcement carries the park-time lock stamp.
    #[test]
    fn a_batch_is_addressed_to_the_session_that_asked() {
        let (asks, emit, sink) = harness();
        let asked = SessionSlot::thread("Default", "forge", "vault-thread");
        let _held = asks.register_batch(&asked, a_batch_draft(), true);

        let announced = emit.take();
        match announced.first().expect("the card is announced") {
            VaultUpdate::BatchAskPending { key, draft } => {
                assert_eq!(key, &asked, "the batch is addressed to the thread that asked");
                assert!(draft.needs_unlock, "the park-time lock state is stamped");
            }
            other => panic!("the registration announced something else: {other:?}"),
        }
        assert_eq!(
            sink.noted.lock().as_slice(),
            [(asked.clone(), PendingInteractionKind::Vault)],
            "the host is told one vault ask arrived",
        );
    }

    /// A batch parked on a locked session re-bases when the first unlock
    /// lands: its pushed frame carries the new lock state and keeps its id,
    /// and the record read stamps it the same way.
    #[test]
    fn a_batch_rebases_when_the_first_unlock_lands() {
        let session = a_session();
        let (asks, emit, _sink) =
            harness_with(std::sync::Arc::new(TestEmit::default()), Some(Arc::clone(&session)));
        let (single, _held_single) = asks.register(&caller(), a_draft(), true);
        let (batch_id, _held_batch) = asks.register_batch(&caller(), a_batch_draft(), true);
        emit.take();

        unlocked(&session);
        asks.rebase();

        let mut seen = Vec::new();
        for update in emit.take() {
            if let VaultUpdate::BatchAskPending { draft, .. } = update {
                seen.push(draft);
            }
        }
        assert_eq!(seen.len(), 1, "only the batch card is pushed as a batch");
        assert_eq!(seen[0].id, batch_id);
        assert!(!seen[0].needs_unlock, "the unlock is stamped on the pushed draft");

        let held = asks.asks(&caller());
        assert!(held.iter().any(|ask| ask.id == single), "the single call is still held");
        assert!(
            held.iter().any(|ask| matches!(&ask.payload, PendingAsk::VaultBatch(draft)
                if draft.id == batch_id && !draft.needs_unlock)),
            "the record read restamps the batch from the live session",
        );
    }

    /// A re-lock stamps the parked batch as needing the password again.
    #[test]
    fn a_batch_relock_pushes_a_restamped_frame() {
        let session = a_session();
        unlocked(&session);
        let (asks, emit, _sink) =
            harness_with(std::sync::Arc::new(TestEmit::default()), Some(Arc::clone(&session)));
        let (id, _held) = asks.register_batch(&caller(), a_batch_draft(), false);
        emit.take();

        session.lock();
        asks.rebase();

        let mut seen = Vec::new();
        for update in emit.take() {
            if let VaultUpdate::BatchAskPending { draft, .. } = update {
                seen.push(draft);
            }
        }
        assert_eq!(seen.len(), 1);
        assert_eq!(seen[0].id, id);
        assert!(seen[0].needs_unlock, "the re-lock is stamped on the pushed draft");
    }

    /// A rebase pushes one restamped frame per card whose lock state actually
    /// changed, and a second rebase with the same state emits nothing.
    #[test]
    fn rebase_pushes_only_cards_whose_lock_state_changed() {
        let session = a_session();
        let (asks, emit, _sink) = harness_with(
            std::sync::Arc::new(TestEmit::default()),
            Some(std::sync::Arc::clone(&session)),
        );
        let seat = caller();
        // This card was parked on the locked session with its stamp already
        // matching the live state; the other card's stamp is stale.
        let (parked, _parked_held) = asks.register(&seat, a_draft(), true);
        let (stale, _stale_held) = asks.register(&seat, a_draft(), false);
        emit.take();

        asks.rebase();
        let frames = emit.take();
        assert_eq!(frames.len(), 1, "only the card whose state changed is pushed: {frames:?}");
        match &frames[0] {
            VaultUpdate::AskPending { draft, .. } => {
                assert_eq!(draft.id, stale, "the unchanged-stamp card {parked} is not re-pushed");
                assert!(draft.needs_unlock, "the live lock is stamped on the pushed draft");
            }
            other => panic!("unexpected update: {other:?}"),
        }

        asks.rebase();
        assert!(emit.take().is_empty(), "an unchanged lock state emits nothing");
    }
}

/// The held call's lifecycle through a real registry, for another crate's
/// log-filter test.
#[cfg(feature = "testing")]
pub mod testing {
    use std::sync::Arc;

    use forge_primitives::vault::{VaultAskAnswer, VaultAskDecision, VaultDraft, VaultTool};
    use forge_primitives::{AskSink, PendingInteractionKind, SessionSlot};
    use parking_lot::RwLock;
    use uuid::Uuid;

    use super::VaultAsks;
    use crate::vault::{VaultEmit, VaultUpdate};

    struct SilentEmit;

    impl VaultEmit for SilentEmit {
        fn emit(&self, _update: VaultUpdate) -> bool {
            true
        }
    }

    struct SilentSink;

    impl AskSink for SilentSink {
        fn note(&self, _seat: &SessionSlot, _kind: PendingInteractionKind) {}
        fn resolve(&self, _seat: &SessionSlot, _id: Uuid) {}
    }

    /// Park one call and answer it, so the registry emits its parked and
    /// resolved records under this crate's own target and event names.
    pub fn emit_a_parked_and_resolved_call() {
        let asks =
            VaultAsks::new(Arc::new(RwLock::new(None)), Arc::new(SilentEmit), Arc::new(SilentSink));
        let seat = SessionSlot::orchestrator("Busytools", "forge");
        let (id, _held) =
            asks.register(&seat, VaultDraft::new(VaultTool::Get, "read a password"), false);
        let _ = asks.resolve(
            id,
            &seat,
            VaultAskAnswer {
                decision: VaultAskDecision::Approve,
                master_password: None,
                two_factor: None,
                released: None,
            },
        );
    }
}
