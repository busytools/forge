//! The workspace's half of the vault family's seams.
//!
//! The family owns its session type, its tools and its registry; the
//! workspace owns the machine-wide session (built from `[vault]` at boot and
//! swapped on a reload that changes the section) and the ask sequence. The
//! two meet here: [`VaultPorts`] maps the family's updates onto the wire
//! frames every view draws and numbers its arrivals, and [`VaultHost`]
//! hands the family the live session and the caller's working directory.
//!
//! Nothing in this module holds the family's state: `vault` and `vault_asks`
//! are handles the workspace owns, and the family reads them through the
//! seams.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Weak};

use forge_agent::AgentHandle;
use forge_primitives::{AskSink, PendingInteractionKind, SessionSlot};
use forge_tools::vault::{
    VaultClient, VaultEmit, VaultError, VaultHost, VaultSession, VaultState, VaultUpdate,
};
use parking_lot::Mutex;

use crate::protocol::SessionUpdate;
use crate::update_fanout::UpdateFanout;
use crate::workspace::Workspace;

/// What an enrolment claim answered when the purpose row matched.
///
/// The hand-written `Debug` below redacts the token, and the field is
/// `Zeroizing` so a claim that is never sent wipes its copy when it drops.
#[derive(Clone)]
pub struct VaultClaim {
    /// The refresh token the session holds now, when it holds one. A locked
    /// session has none, and the connection is still marked: the next
    /// rotation reaches it once the session opens. **`Some` is the whole
    /// row-match fact**: the claim exists only when the row carries the vault
    /// purpose; a locked session holds no token.
    pub refresh_token: Option<zeroize::Zeroizing<String>>,
}

impl std::fmt::Debug for VaultClaim {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultClaim")
            .field("refresh_token", &self.refresh_token.as_ref().map(|_| "[redacted]"))
            .finish()
    }
}

/// The workspace's vault-enrolment authority, under one lock: the epoch a
/// clear bumps, each connection's grant with the epochs it rests on, and the
/// enrolments each connection is linked to.
#[derive(Default)]
pub(crate) struct VaultEnrolState {
    /// Bumped whenever every grant is cleared, so a grant inserted across a
    /// clear cannot be honoured later.
    pub(crate) workspace_epoch: u64,
    /// Bumped on every whole-store clear and every revoke that removed a vault
    /// purpose (whether or not a connection is linked), so an unlock proof or
    /// a fenced link in flight across such a clear cannot insert a grant or
    /// link afterwards; a non-vault or no-op revoke leaves it, a closing
    /// connection's grant is dropped without it (the `open` set refuses that
    /// connection's later proof) and a take spends without it.
    pub(crate) clear_seq: u64,
    /// The grant each connection holds: the session instance its unlock
    /// proved, that session's generation and the workspace epoch it was
    /// issued under.
    pub(crate) grants: HashMap<u64, VaultEnrolGrant>,
    /// The enrolment ids each connection claimed, released or enrolled, so a
    /// revoke of one clears that connection's grant.
    pub(crate) links: HashMap<u64, HashSet<uuid::Uuid>>,
    /// The connections the transport currently holds open. A grant is never
    /// inserted for a closed connection, so a detached unlock task cannot
    /// write authority past the connection's end.
    pub(crate) open: HashSet<u64>,
}

/// One connection's vault enrolment grant: the session instance that proved
/// the unlock, that session's lock generation and the workspace epoch it was
/// issued under. Every part must still match at use, or the grant is stale
/// and pruned.
#[derive(Clone)]
pub(crate) struct VaultEnrolGrant {
    pub(crate) session: Weak<VaultSession>,
    pub(crate) session_epoch: u64,
    pub(crate) workspace_epoch: u64,
}

/// A grant removed from the state by an atomic take, with the connection and
/// clear fence it was taken under, so a failed enrol can restore it.
pub(crate) struct TakenVaultEnrolGrant {
    pub(crate) connection: u64,
    pub(crate) grant: VaultEnrolGrant,
    pub(crate) clear_seq: u64,
}

/// Validate the live session under a held `vault_enrol` lock and prune stale
/// grants. A missing or locked session clears every grant and bumps the
/// epochs under the same lock, so the caller's own observation cannot be
/// raced by a grant inserted after it read the session.
fn validated_session_locked(
    state: &mut VaultEnrolState,
    session: Option<Arc<VaultSession>>,
) -> Option<Arc<VaultSession>> {
    let current = match session {
        Some(session) if !session.is_locked() => session,
        _ => {
            clear_all_grants_locked(state);
            return None;
        }
    };
    prune_grants(state, &current);
    Some(current)
}

/// Keep only the grants whose proving session instance is still installed,
/// still at the generation it proved and still under the current workspace
/// epoch.
fn prune_grants(state: &mut VaultEnrolState, current: &Arc<VaultSession>) {
    let generation = current.approval_generation();
    let workspace_epoch = state.workspace_epoch;
    state.grants.retain(|_, grant| {
        grant.session.upgrade().is_some_and(|bound| Arc::ptr_eq(&bound, current))
            && grant.session_epoch == generation
            && grant.workspace_epoch == workspace_epoch
    });
}

/// Clear every grant and bump both the workspace epoch and the clear fence,
/// under a caller-held lock.
fn clear_all_grants_locked(state: &mut VaultEnrolState) {
    state.workspace_epoch = state.workspace_epoch.wrapping_add(1);
    state.clear_seq = state.clear_seq.wrapping_add(1);
    state.grants.clear();
}

/// Drop the grants of connections linked to `id` and bump the clear fence so
/// a proof already in flight across the clear cannot insert one afterwards.
/// The workspace epoch is left alone: unrelated connections' grants stay
/// valid.
fn clear_linked_grants_locked(state: &mut VaultEnrolState, id: uuid::Uuid) -> Vec<u64> {
    state.clear_seq = state.clear_seq.wrapping_add(1);
    let mut cleared = Vec::new();
    let VaultEnrolState { grants, links, .. } = state;
    links.retain(|connection, linked| {
        if linked.remove(&id) && grants.remove(connection).is_some() {
            cleared.push(*connection);
        }
        !linked.is_empty()
    });
    cleared
}

/// The debug record a locked-session observation leaves once the lock is
/// dropped.
fn log_locked_observe_clear() {
    tracing::debug!(
        event_name = "vault_enrol_grant_cleared",
        cause = "locked-observe",
        "every vault enrolment grant was cleared"
    );
}

/// The most enrolments one connection may link to; a defensive cap because
/// the ids are client-supplied.
const MAX_VAULT_ENROL_LINKS: usize = 64;

/// The family's updates mapped onto the workspace's wire, plus the ask
/// numbering its registry reports through.
pub(crate) struct VaultPorts {
    updates: UpdateFanout,
    pending_seq: Arc<Mutex<HashMap<SessionSlot, u64>>>,
}

impl VaultPorts {
    pub(crate) fn new(
        updates: UpdateFanout,
        pending_seq: Arc<Mutex<HashMap<SessionSlot, u64>>>,
    ) -> Self {
        Self { updates, pending_seq }
    }
}

impl VaultEmit for VaultPorts {
    fn emit(&self, update: VaultUpdate) -> bool {
        match update {
            // The answering send reports whether a dock took the card; the
            // call parks either way, so the report ends nothing.
            VaultUpdate::AskPending { key, draft } => {
                self.updates.send_answering(SessionUpdate::VaultAskPending { key, draft: *draft })
            }
            VaultUpdate::BatchAskPending { key, draft } => self
                .updates
                .send_answering(SessionUpdate::VaultBatchAskPending { key, draft: *draft }),
            VaultUpdate::AskResolved { key, id, ending } => {
                self.updates.send(SessionUpdate::VaultAskResolved { key, id, ending })
            }
            VaultUpdate::LockChanged { locked } => {
                self.updates.send(SessionUpdate::VaultLockChanged { locked })
            }
            VaultUpdate::Rotated { refresh_token } => {
                self.updates.send(SessionUpdate::VaultRotated {
                    refresh_token: refresh_token.as_str().to_owned(),
                })
            }
        }
    }
}

impl AskSink for VaultPorts {
    fn note(&self, seat: &SessionSlot, _kind: PendingInteractionKind) {
        // The one counter the workspace's own registries bump too: the number
        // is the ask's identity on the wire.
        crate::workspace::note_ask_in(&self.pending_seq, seat);
    }

    fn resolve(&self, _seat: &SessionSlot, _id: uuid::Uuid) {
        // **The source's own read clears the mark.** `AskSource::held` is
        // what `pending_interaction` walks, so a settled call leaves the
        // ledger by leaving the registry - there is no per-ask state here to
        // clear, and the sequence deliberately does not move (an answer that
        // shrinks a batch is not news).
    }
}

#[async_trait::async_trait]
impl VaultHost for Workspace {
    fn session(&self) -> Option<Arc<VaultSession>> {
        self.vault.read().clone()
    }

    fn cwd(&self, seat: &SessionSlot) -> Option<PathBuf> {
        self.cwd_for_session(seat).map(PathBuf::from)
    }

    fn seat_live(&self, seat: &SessionSlot) -> bool {
        self.session_is_live(seat)
    }

    /// The origin of the seat's current tab, read through the browser family
    /// the same way a session's own `browser_evaluate` call is.
    ///
    /// **Only the evaluate's `### Result` block is read.** The family dresses
    /// an evaluate answer with the result, the code it ran and more, so the
    /// raw text is never the value; taking it whole read the dressing as an
    /// origin and the comparison then failed on every call.
    async fn browser_origin(&self, seat: &SessionSlot) -> Result<String, String> {
        let parts = self
            .browser_call(
                seat,
                "browser_evaluate",
                serde_json::json!({ "function": "() => location.origin" }),
            )
            .await
            .map_err(|why| {
                tracing::debug!(
                    event_name = "vault_origin_call_failed",
                    seat = %seat.display(),
                    reason = %why,
                    "a vault fill's origin read failed"
                );
                // **The failure's own words ride the refusal.** A missing
                // browser host and a driver error are different problems with
                // different fixes, so neither is folded into "no origin" -
                // that sentence is kept for the answer that truly had none.
                format!("the tab's origin could not be read: {why}")
            })?;
        let text = browser_text(&parts);
        let origin = evaluate_string(&text);
        if origin.is_empty() {
            tracing::debug!(
                event_name = "vault_fill_no_origin",
                seat = %seat.display(),
                "the tab answered an evaluate without a result block"
            );
            return Err("the tab reports no origin".to_owned());
        }
        Ok(origin)
    }

    /// **Type the value into the seat's tab, in process.** Both paths are one
    /// `browser_evaluate`: the function checks the tab's origin first, so a
    /// page that navigated between the card and the typing takes nothing, and
    /// then sets the value through the platform's own setter. The value rides
    /// the call's arguments - it is embedded as a JSON string literal - and
    /// crosses no tool result and no model context.
    ///
    /// **No failure message carries page text.** The function answers a fixed
    /// sentinel, and every error below is a fixed sentence, because the
    /// driver's dressing includes the script it ran - the script that holds
    /// the secret.
    async fn browser_fill(
        &self,
        seat: &SessionSlot,
        target: Option<&str>,
        value: &str,
        expected_origin: &str,
    ) -> Result<(), String> {
        let literal =
            serde_json::to_string(value).map_err(|_| "the value did not encode".to_owned())?;
        let expected = serde_json::to_string(expected_origin)
            .map_err(|_| "the origin did not encode".to_owned())?;
        let function = format!(
            "(el) => {{ if (location.origin !== {expected}) return 'origin moved'; const node = \
             el ?? document.activeElement; if (node === null || node === undefined) return 'no \
             focused element'; const proto = node instanceof HTMLTextAreaElement ? \
             HTMLTextAreaElement.prototype : HTMLInputElement.prototype; const setter = \
             Object.getOwnPropertyDescriptor(proto, 'value')?.set; if (setter === undefined) \
             return 'no value setter'; setter.call(node, {literal}); \
             node.dispatchEvent(new Event('input', {{ bubbles: true }})); \
             node.dispatchEvent(new Event('change', {{ bubbles: true }})); return 'filled'; }}"
        );
        let mut args = serde_json::json!({ "function": function });
        if let Some(target) = target {
            args["target"] = serde_json::json!(target);
        }
        let parts = self.browser_call(seat, "browser_evaluate", args).await.map_err(|_why| {
            // **The driver's own words are not passed on**: its failure
            // text can carry the script it ran, and the script holds the
            // value. The detail is not logged either, for the same
            // reason.
            tracing::debug!(
                event_name = "vault_fill_call_failed",
                seat = %seat.display(),
                "a vault fill's page call failed"
            );
            "the page did not take the value; nothing was typed".to_owned()
        })?;
        let text = browser_text(&parts);
        fill_sentinel(&text).map_err(|error| {
            tracing::debug!(
                event_name = "vault_fill_refused",
                seat = %seat.display(),
                reason = %error,
                "a vault fill's page call did not take the value"
            );
            error
        })
    }
}

impl Workspace {
    async fn browser_call(
        &self,
        seat: &SessionSlot,
        tool: &str,
        args: serde_json::Value,
    ) -> Result<Vec<forge_primitives::browser::BrowserPart>, String> {
        let host = self.browser_host().ok_or_else(|| crate::browser::NO_BROWSER_HOST.to_owned())?;
        host.call(seat, tool, args).await
    }
}

/// **The evaluate's own result, never its dressing.** The family answers a
/// page call as `### Result\n<value>\n### Ran Playwright code\n<script>`; the
/// value is the first block, and the script after it is never read.
fn evaluate_result(text: &str) -> &str {
    let result = text.split_once("### Result\n").map_or(text, |(_, rest)| rest);
    result.split("\n### ").next().unwrap_or(result).trim()
}

/// **A result block as its value.** The pinned driver JSON-encodes an
/// evaluate result, so a function that answers a string crosses as the
/// quoted block (`"filled"`), not the bare word. A block that is not a JSON
/// string is answered unchanged, so a non-string result still reaches the
/// caller's own match rather than being lost.
fn evaluate_string(text: &str) -> String {
    let block = evaluate_result(text);
    serde_json::from_str::<String>(block).unwrap_or_else(|_| block.to_owned())
}

/// Map a fill's evaluate answer to its outcome, **in fixed sentences**: the
/// answer's own text is never interpolated, because the dressing holds the
/// script and the script holds the secret.
fn fill_sentinel(text: &str) -> Result<(), String> {
    let answer = evaluate_string(text);
    match answer.as_str() {
        "filled" => Ok(()),
        "origin moved" => Err("the tab's origin changed; nothing was typed".to_owned()),
        "no focused element" => {
            Err("the focused element takes no value; focus the field first".to_owned())
        }
        "no value setter" => Err("the focused element takes no value".to_owned()),
        _ => Err("the page did not take the value".to_owned()),
    }
}

/// The text parts a browser call answered, joined.
fn browser_text(parts: &[forge_primitives::browser::BrowserPart]) -> String {
    parts
        .iter()
        .filter_map(|part| match part {
            forge_primitives::browser::BrowserPart::Text { text } => Some(text.as_str()),
            forge_primitives::browser::BrowserPart::Image { .. } => None,
        })
        .collect()
}

/// The purpose a rotation claim is checked against, whichever purpose the
/// client's wire field names: the token a claim answers is the vault's.
pub(crate) const VAULT_PURPOSE: &str = "vault";

/// The refusal an enrolment answers on a connection that has not proved a
/// person-present unlock of the shared vault.
pub(crate) const VAULT_UNLOCK_FIRST_ENROL: &str = "the vault must be unlocked on this connection first: unlock it with the master password or an enrolled device's gesture, then enrol this device";

/// The refusal a revoke answers on a connection that has not proved a
/// person-present unlock of the shared vault.
pub(crate) const VAULT_UNLOCK_FIRST_REVOKE: &str = "the vault must be unlocked on this connection first: lock and unlock it here with the master password or an enrolled device's gesture, then revoke";

/// An unlocked vault session over no network, for this crate's test suites.
#[cfg(test)]
pub(crate) fn test_unlocked_vault_session() -> Result<Arc<VaultSession>, VaultError> {
    use forge_tools::vault::VaultConfig;
    use forge_tools::vault::crypto::{Unlocked, make_symmetric_key};
    use forge_tools::vault::session::{test_install_unlocked, test_session};

    let config = VaultConfig {
        url: "http://127.0.0.1:1".to_owned(),
        email: "vault@example.com".to_owned(),
        idle_minutes: None,
    };
    let session = Arc::new(test_session(&config, None, "test")?);
    test_install_unlocked(
        &session,
        Unlocked {
            user_key: make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        },
    );
    Ok(session)
}

impl Workspace {
    /// Drop the cached vault read approvals held for one seat. Clears on
    /// any seat release - a despawn, a close, a cascade or a failed
    /// transition - and on a spawn or heal attempt that fails before the
    /// seat connects, unless a live replacement already owns the slot. A
    /// fresh-spawn registration clears as the new occupant starts, so a
    /// task-less `/new` on a crashed seat clears; `/new` and `/resume` on a
    /// live seat keep them, and a task-less `/resume` keeps them too. A
    /// connected occupant's crash exit keeps them while a heal is pending;
    /// a death forge will not heal (healing off, ineligible, attempts used
    /// up, or the seat's project gone from config) clears them, only while
    /// the dying task still owns the slot; a stale death from a superseded
    /// task and a stopped seat's death clear nothing.
    pub(crate) fn clear_vault_seat_approvals(&self, seat: &SessionSlot) {
        self.failed_pre_connect_attempts.lock().remove(seat);
        if let Some(session) = self.session() {
            session.clear_seat_approvals(seat);
        }
    }

    /// Record a failed pre-connect attempt on `seat` only while the dying
    /// task still owns the slot, with the ownership re-check and the insert
    /// atomic under the pool lock.
    ///
    /// **Ownership and the insert are one step against a registration.** A
    /// successor registers its teardown signal, consumes a recorded failed
    /// attempt, clears the seat's approvals and inserts its command sender
    /// and pool entry under the same pool lock. Holding that lock across
    /// this re-check and the insert means no successor can register between
    /// them: either the record lands first and that registration consumes
    /// it, or the successor is already in place and nothing is recorded. A
    /// stale insert after the successor cleared would otherwise leave a
    /// record for a later heal-resume registration to consume, clearing the
    /// connected occupant's crash-kept approvals.
    ///
    /// Ownership is the same pair the task's exits read: the slot's current
    /// teardown signal is `owner`, or the pooled handle is `handle`. The
    /// lock order is the pool, then the teardown map (as registration and
    /// the death clear take it); the failed-attempt set's lock is a leaf.
    /// Callers record only for a task that never connected - a connected
    /// occupant's crash keeps its approvals. Answers whether it recorded.
    pub(crate) fn record_failed_pre_connect_attempt_if_current(
        &self,
        seat: &SessionSlot,
        owner: Option<&tokio::sync::watch::Sender<bool>>,
        handle: &Arc<AgentHandle>,
    ) -> bool {
        let pool = self.pool.lock();
        let owns_seat = self.is_current_task(seat, owner)
            || pool.get(seat).is_some_and(|pooled| Arc::ptr_eq(&pooled.handle, handle));
        if !owns_seat {
            return false;
        }
        self.failed_pre_connect_attempts.lock().insert(seat.clone());
        true
    }

    /// Consume `seat`'s recorded failed pre-connect attempt, answering
    /// whether there was one for this registration to clear.
    pub(crate) fn take_failed_pre_connect_attempt(&self, seat: &SessionSlot) -> bool {
        self.failed_pre_connect_attempts.lock().remove(seat)
    }

    /// Drop `seat`'s cached vault read approvals after a spawn or heal
    /// attempt failed before the seat connected, unless a live session task
    /// owns the slot.
    ///
    /// **The failure can race a successor.** A concurrent spawn or heal may
    /// already hold the slot behind a pooled handle with a running task, or
    /// a routable command sender. Clearing there would take the live
    /// replacement's approvals, so the clear is fenced on the same liveness
    /// the spawn fast path reads: an unanswered teardown signal beside a
    /// pooled entry, or a registered command sender. A predecessor that
    /// already released the pool entry (a connected occupant's crash exit
    /// waiting to heal) holds no slot and does not fence the clear.
    ///
    /// **The fence and the clear are one step against a spawn.** A spawn
    /// registers its teardown signal and command sender and inserts its pool
    /// entry under the pool lock, the entry last; holding that same lock
    /// across the fence re-check and the clear means no replacement can
    /// register between them. The lock order is the spawn's - pool, then the
    /// teardown map and the sender map - and the vault cache's own lock is a
    /// leaf, so nothing here can invert it.
    pub(crate) fn clear_vault_seat_approvals_after_failed_attempt(&self, seat: &SessionSlot) {
        let pool = self.pool.lock();
        let pooled_with_task = pool.contains_key(seat) && self.pooled_handle_has_task(seat);
        if self.session_is_live(seat) || pooled_with_task {
            return;
        }
        #[cfg(any(test, feature = "testing"))]
        if let Some(probe) = self.vault_clear_probe.lock().clone() {
            probe();
        }
        self.clear_vault_seat_approvals(seat);
    }

    /// Drop `seat`'s cached vault read approvals for a death the supervisor
    /// will not heal, only while the dying task still owns the slot.
    ///
    /// **The dying task's identity is its teardown signal.** A successor
    /// registration mints a fresh signal into the slot's map under the pool
    /// lock before it inserts its sender and pooled entry, so holding the
    /// pool lock while checking the map proves no live successor owns the
    /// slot: a stale death from a superseded task fails the check and leaves
    /// the successor's cache alone. A death with no task identity (`None`)
    /// cannot prove ownership and clears nothing.
    pub(crate) fn clear_vault_seat_approvals_on_death(
        &self,
        seat: &SessionSlot,
        owner: Option<&tokio::sync::watch::Sender<bool>>,
    ) {
        #[cfg(any(test, feature = "testing"))]
        {
            let probe = self.death_clear_probe.lock().clone();
            if let Some(probe) = probe {
                probe();
            }
        }
        let _pool = self.pool.lock();
        if !self.is_current_task(seat, owner) {
            return;
        }
        self.clear_vault_seat_approvals(seat);
    }

    /// The material a client wraps to enrol this device, read atomically
    /// with the connection's grant. Under one `vault_enrol` lock the live
    /// session is validated, `initiator`'s grant is checked, and only then
    /// is the session's `enrolment_material()` read: a linked revoke that
    /// lands between a separate grant check and material read cannot leave
    /// the session handing material to a connection whose grant it cleared.
    /// Lock order: vault_enrol, then the vault read, as
    /// `grant_vault_enrolment` documents.
    pub(crate) fn vault_enrolment_material_for(
        &self,
        initiator: Option<u64>,
    ) -> Option<forge_primitives::vault::VaultReleased> {
        let connection = initiator?;
        let mut state = self.vault_enrol.lock();
        let session = self.vault.read().clone();
        let Some(current) = validated_session_locked(&mut state, session) else {
            drop(state);
            log_locked_observe_clear();
            return None;
        };
        if !state.grants.contains_key(&connection) {
            return None;
        }
        current.enrolment_material()
    }

    /// Record that `connection` is open, so a grant may be issued to it.
    pub fn register_vault_connection(&self, connection: u64) {
        self.vault_enrol.lock().open.insert(connection);
    }

    /// Grant `connection` the right to read the vault enrolment material
    /// and enrol one device, after a verified unlock on that connection that
    /// proved the session instance `proving` at `session_epoch`. Inserted
    /// only while the connection is open, the clear fence captured when the
    /// proof began (`fence`) is unchanged, the installed session is still
    /// `proving`, unlocked and at that generation, and the workspace epoch
    /// has not moved; a closed connection, a missing or replaced session, a
    /// locked one, a moved generation, a clear that bumped either epoch or a
    /// started proof whose clear fence moved grants nothing. The grant records
    /// the proving instance and epochs it was issued under and is honoured
    /// only while every part still matches.
    pub(crate) fn grant_vault_enrolment(
        &self,
        connection: u64,
        session_epoch: u64,
        proving: &Arc<VaultSession>,
        fence: u64,
    ) -> bool {
        let mut state = self.vault_enrol.lock();
        if state.clear_seq != fence || !state.open.contains(&connection) {
            return false;
        }
        // Lock order: vault_enrol, then the vault read. No caller holds the
        // vault lock while taking vault_enrol.
        let session = self.vault.read().clone();
        let Some(current) = session else { return false };
        if !Arc::ptr_eq(&current, proving)
            || current.is_locked()
            || current.approval_generation() != session_epoch
        {
            return false;
        }
        let workspace_epoch = state.workspace_epoch;
        state.grants.insert(
            connection,
            VaultEnrolGrant { session: Arc::downgrade(proving), session_epoch, workspace_epoch },
        );
        true
    }

    /// Whether `initiator` holds a vault enrolment grant for the live
    /// session. The `vault_enrol` lock is taken before the session is read,
    /// so a grant observation cannot be raced into a stale clear. A missing
    /// or locked session clears every grant and answers false. A grant is
    /// honoured only while its proving session instance is still installed
    /// and unlocked, its session generation equals the session's current
    /// approval generation and its workspace epoch equals the state's; any
    /// mismatch is pruned, so a grant never revives after a lock the workspace
    /// did not see, a replaced session, or a clear that bumped the epoch.
    pub(crate) fn vault_enrolment_granted(&self, initiator: Option<u64>) -> bool {
        let Some(connection) = initiator else {
            return false;
        };
        let mut state = self.vault_enrol.lock();
        let session = self.vault.read().clone();
        if validated_session_locked(&mut state, session).is_none() {
            drop(state);
            log_locked_observe_clear();
            return false;
        }
        state.grants.contains_key(&connection)
    }

    /// Take `initiator`'s vault enrolment grant atomically: validate the live
    /// session, prune stale grants and remove the connection's grant under
    /// one `vault_enrol` lock. The returned grant carries the connection and
    /// the clear fence at take time, so a failed write can restore it only
    /// while nothing moved. One unlock enrols one device.
    pub(crate) fn take_vault_enrolment_grant(
        &self,
        initiator: Option<u64>,
    ) -> Option<TakenVaultEnrolGrant> {
        let connection = initiator?;
        let mut state = self.vault_enrol.lock();
        let session = self.vault.read().clone();
        if validated_session_locked(&mut state, session).is_none() {
            drop(state);
            log_locked_observe_clear();
            return None;
        }
        let grant = state.grants.remove(&connection)?;
        let clear_seq = state.clear_seq;
        drop(state);
        tracing::debug!(
            event_name = "vault_enrol_grant_consumed",
            connection,
            "a vault enrolment grant was spent"
        );
        Some(TakenVaultEnrolGrant { connection, grant, clear_seq })
    }

    /// Put back a grant a failed enrolment took, but only while the
    /// connection is still open, the installed session is still the same
    /// unlocked instance at the same generation, the workspace epoch still
    /// matches the grant's and the clear fence has not moved. The restored or
    /// refused outcome is recorded with the connection and the refusing
    /// cause, never a secret.
    pub(crate) fn restore_vault_enrolment_grant(&self, taken: &TakenVaultEnrolGrant) {
        let mut state = self.vault_enrol.lock();
        let refused = if state.clear_seq != taken.clear_seq {
            Some("clear-fence")
        } else if state.workspace_epoch != taken.grant.workspace_epoch {
            Some("epoch")
        } else if !state.open.contains(&taken.connection) {
            Some("closed")
        } else {
            let session = self.vault.read().clone();
            let bound = taken.grant.session.upgrade();
            match (session, bound) {
                (Some(current), Some(bound))
                    if !current.is_locked()
                        && Arc::ptr_eq(&bound, &current)
                        && current.approval_generation() == taken.grant.session_epoch =>
                {
                    state.grants.insert(taken.connection, taken.grant.clone());
                    None
                }
                _ => Some("session"),
            }
        };
        drop(state);
        if let Some(cause) = refused {
            tracing::debug!(
                event_name = "vault_enrol_grant_restore_refused",
                connection = taken.connection,
                cause,
                "a taken vault enrolment grant was not restored"
            );
        } else {
            tracing::debug!(
                event_name = "vault_enrol_grant_restored",
                connection = taken.connection,
                "a taken vault enrolment grant was restored"
            );
        }
    }

    /// The current clear fence, read before a row check or store write so the
    /// link that follows is refused when a clear landed in between.
    pub fn vault_enrol_clear_seq(&self) -> u64 {
        self.vault_enrol.lock().clear_seq
    }

    /// Record that `initiator` claimed, released or enrolled `id`, so a
    /// revoke of that enrolment clears the connection's grant. Inserts only
    /// while the clear fence `fence` captured before the row check or store
    /// write is still current: a clear that landed in between moved it, and
    /// the link must not join an enrolment the clear already reached.
    pub(crate) fn link_vault_enrolment(&self, initiator: Option<u64>, id: uuid::Uuid, fence: u64) {
        let Some(connection) = initiator else {
            return;
        };
        let mut state = self.vault_enrol.lock();
        if state.clear_seq != fence {
            return;
        }
        let links = state.links.entry(connection).or_default();
        if links.contains(&id) || links.len() < MAX_VAULT_ENROL_LINKS {
            links.insert(id);
        }
    }

    /// Drop the grant of every connection whose links contain `id`: a
    /// revoked device's open connection cannot re-enrol or revoke again. The
    /// clear fence moves under the same lock so a proof already in flight for
    /// a linked connection cannot insert a grant afterwards; the workspace
    /// epoch is untouched, so unrelated connections keep theirs.
    pub(crate) fn clear_vault_grants_for_enrolment(&self, id: uuid::Uuid) {
        let cleared = {
            let mut state = self.vault_enrol.lock();
            clear_linked_grants_locked(&mut state, id)
        };
        for connection in cleared {
            tracing::debug!(
                event_name = "vault_enrol_grant_cleared",
                cause = "linked-revoke",
                connection,
                enrolment = %id,
                "a vault enrolment grant was cleared"
            );
        }
    }

    /// Drop every vault enrolment grant and bump the workspace epoch and the
    /// clear fence, so a grant inserted across the clear is not honoured
    /// later and a proof already in flight cannot insert one afterwards.
    /// Called by a lock (after the session locks), a rebuilt `[vault]` session
    /// and an observed locked session.
    pub(crate) fn clear_all_vault_grants(&self, cause: &str) {
        {
            let mut state = self.vault_enrol.lock();
            clear_all_grants_locked(&mut state);
        }
        tracing::debug!(
            event_name = "vault_enrol_grant_cleared",
            cause,
            "every vault enrolment grant was cleared"
        );
    }

    /// Drop a closed connection's grant, its links and its open mark.
    pub fn forget_vault_connection(&self, connection: u64) {
        let mut state = self.vault_enrol.lock();
        state.open.remove(&connection);
        let had_grant = state.grants.remove(&connection).is_some();
        let had_links = state.links.remove(&connection).is_some();
        drop(state);
        if had_grant || had_links {
            tracing::debug!(
                event_name = "vault_enrol_grant_cleared",
                cause = "connection-close",
                connection,
                "a closing connection's vault enrolment state was cleared"
            );
        }
    }

    /// Record that `connection` named a matched `enrolment` in a claim; the
    /// surface calls this only after the row check matched, with the clear
    /// fence read before that check. A claim is a routing signal, not proof
    /// of possession; the link is what makes a later revoke of that
    /// enrolment clear this connection's grant.
    pub fn vault_record_enrolment_claim(&self, connection: u64, enrolment: &str, fence: u64) {
        if let Ok(id) = uuid::Uuid::parse_str(enrolment.trim()) {
            self.link_vault_enrolment(Some(connection), id, fence);
        }
    }

    /// Install a vault enrolment grant for `connection` in tests, where the
    /// unlock round-trip is not what the test exercises. The grant is bound
    /// to the currently installed session at its current generation and the
    /// current workspace epoch; with no session installed nothing is
    /// inserted.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_grant_vault_enrolment(&self, connection: u64) {
        self.register_vault_connection(connection);
        let session = self.vault.read().clone();
        let Some(session) = session else { return };
        let session_epoch = session.approval_generation();
        let mut state = self.vault_enrol.lock();
        let workspace_epoch = state.workspace_epoch;
        state.grants.insert(
            connection,
            VaultEnrolGrant { session: Arc::downgrade(&session), session_epoch, workspace_epoch },
        );
    }

    /// Whether `connection` holds a raw grant entry, without consulting the
    /// session - for tests that pin a clear or a closing connection.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_vault_enrolment_granted(&self, connection: u64) -> bool {
        self.vault_enrol.lock().grants.contains_key(&connection)
    }

    /// **An enrolment claim**: `Some` whenever this device's vault purpose
    /// row exists, with the refresh token the session holds now when it holds
    /// one. The row must carry the vault purpose; a locked session holds no
    /// token.
    ///
    /// **The vault purpose is the check, whatever the wire names.** The
    /// client's `purpose` field still crosses for its own reasons, but the
    /// token this answers is the vault's refresh token, so a device enrolled
    /// only for another purpose must not receive it.
    ///
    /// **Row-verified and token-available are different facts.** A claim
    /// that lands while the vault is locked must still mark the connection:
    /// the token arrives with the next rotation, and a claim refused for a
    /// locked session would mean the common start - locked, claimed, then
    /// unlocked - drops every rotation for the only device that needed it.
    ///
    /// **The claim is a routing signal inside the socket's trust boundary,
    /// not proof of possession.** The enrolment id rides every
    /// `BiometricEnrolmentsChanged` frame to every view, so any socket peer
    /// can name it; what the claim adds is the core's purpose row check, and
    /// what bounds it is the socket's bind: the socket is unauthenticated and
    /// authorisation is not implemented. The token is the session's current
    /// one; the enrolment
    /// material command now answers only a connection holding a
    /// person-present unlock grant, so the claim stays the wider door: it
    /// hands the current refresh token to a connection naming an existing
    /// enrolment id while the socket is unauthenticated.
    pub fn vault_enrolment_claim(&self, enrolment: &str, _purpose: &str) -> Option<VaultClaim> {
        let id = uuid::Uuid::parse_str(enrolment.trim()).ok()?;
        if !self.biometric_holds_purpose(id, VAULT_PURPOSE) {
            return None;
        }
        Some(VaultClaim {
            refresh_token: self
                .vault
                .read()
                .as_ref()
                .and_then(|session| session.current_refresh_token()),
        })
    }

    /// Whether a connection's claimed enrolment still holds the vault
    /// purpose row - the re-check each rotation delivery makes, so a revoked
    /// device's open connection stops hearing tokens at once.
    pub fn vault_claim_holds(&self, id: &str) -> bool {
        uuid::Uuid::parse_str(id.trim())
            .is_ok_and(|id| self.biometric_holds_purpose(id, VAULT_PURPOSE))
    }

    /// Install a shared vault session for tests: compiled for this crate's
    /// own tests and for the `testing` feature a consumer's tests build with.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_install_vault_session(&self, session: Arc<forge_tools::vault::VaultSession>) {
        *self.vault.write() = Some(session);
    }

    /// The shared vault session's state - `None` when no `[vault]` is
    /// configured.
    pub fn vault_state(&self) -> Option<VaultState> {
        let session = self.vault.read().clone()?;
        Some(VaultState { locked: session.is_locked(), idle_minutes: session.idle_minutes() })
    }

    /// Re-stamp every call still parked after the shared session's lock state
    /// changed, from the live session. A card whose sibling unlocked is an
    /// ordinary approve card from here; a re-lock asks for the password again.
    pub(crate) fn rebase_vault_asks(&self) {
        self.vault_asks.rebase();
    }
}

/// The production vault clients: the machine's extra TLS roots, `https_only`,
/// the account's own user agent, and the vault family's bounds. The download
/// client takes a longer read and total bound because an attachment is opaque
/// ciphertext up to the server's cap.
///
/// This stays with the workspace because the trust setup is `forge-env`'s,
/// and the family must not depend on it to build a client.
pub(crate) fn production_client(base: &str) -> Result<VaultClient, VaultError> {
    use forge_tools::vault::client::{
        CONNECT_TIMEOUT, DOWNLOAD_READ_TIMEOUT, DOWNLOAD_TIMEOUT, READ_TIMEOUT, REQUEST_TIMEOUT,
    };
    let build = |read_timeout: std::time::Duration, timeout: std::time::Duration| {
        forge_env::http_trust::with_extra_roots(
            reqwest::Client::builder()
                .user_agent(forge_tools::vault::client::user_agent())
                .https_only(true)
                .connect_timeout(CONNECT_TIMEOUT)
                .read_timeout(read_timeout)
                .timeout(timeout),
        )
        .build()
        .map_err(VaultError::Http)
    };
    VaultClient::with_clients(
        base,
        build(READ_TIMEOUT, REQUEST_TIMEOUT)?,
        build(DOWNLOAD_READ_TIMEOUT, DOWNLOAD_TIMEOUT)?,
    )
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use crate::protocol::Command;
    use forge_primitives::vault::{VaultAskAnswer, VaultAskDecision, VaultDraft, VaultTool};

    fn unlocked_session() -> Arc<VaultSession> {
        test_unlocked_vault_session().expect("a session")
    }

    /// **The vault lock is a command**, so its dispatch arm is pinned:
    /// `VaultLock` locks the shared session, clears the whole approval cache
    /// (a cached read after the lock has to park again for the password),
    /// and announces the change every view redraws on. The vault page's lock
    /// press and the enrolment rotation's watcher dispatch it.
    #[test]
    fn the_lock_command_locks_the_shared_session() {
        let (workspace, _rx) = Workspace::testing_stub();
        let session = unlocked_session();
        *workspace.vault.write() = Some(Arc::clone(&session));
        let seat = SessionSlot::orchestrator("Default", "forge");
        let other = SessionSlot::thread("Default", "forge", "reviewer");
        session.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&seat), "precondition: the seat is cached");
        assert!(session.test_has_seat_approvals(&other), "precondition: the other seat is cached");

        assert!(!workspace.vault_state().expect("a vault").locked, "the session starts open");
        workspace.dispatch(Command::VaultLock).expect("the lock routes");
        assert!(workspace.vault_state().expect("a vault").locked, "the shared session locked");
        assert!(session.is_locked(), "the session the family reads is the one that locked");
        assert!(!session.test_has_seat_approvals(&seat), "the lock clears the seat's cache");
        assert!(!session.test_has_seat_approvals(&other), "and every other seat's too");
    }

    /// **A routable command sender alone fences the failed-attempt clear.**
    /// The replacement need not be pooled: a registered sender is a live
    /// task, and the clear must leave its approvals alone.
    #[test]
    fn the_failed_attempt_clear_fences_on_a_routable_command_sender() {
        let (workspace, _rx) = Workspace::testing_stub();
        let session = unlocked_session();
        workspace.test_install_vault_session(Arc::clone(&session));
        let seat = SessionSlot::orchestrator("Default", "forge");
        let other = SessionSlot::thread("Default", "forge", "reviewer");
        session.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&seat), "precondition: the seat is cached");
        let (commands, _command_rx) = tokio::sync::mpsc::unbounded_channel();
        workspace.command_senders.lock().insert(seat.clone(), commands);

        workspace.clear_vault_seat_approvals_after_failed_attempt(&seat);

        assert!(
            session.test_has_seat_approvals(&seat),
            "a routable command sender keeps the seat's cached approvals",
        );
        assert!(
            session.test_has_item_approval(&seat, "item-1", Some("password")),
            "including the item entry it holds",
        );
        assert!(session.test_has_seat_approvals(&other), "and another seat is untouched");
    }

    /// **A pooled handle with an unanswered task teardown alone fences the
    /// failed-attempt clear.** No command sender is registered here: the
    /// teardown signal beside the pooled entry is the second fence clause
    /// on its own.
    #[test]
    fn the_failed_attempt_clear_fences_on_a_pooled_task_teardown() {
        let (workspace, _rx) = Workspace::testing_stub();
        let session = unlocked_session();
        workspace.test_install_vault_session(Arc::clone(&session));
        let seat = SessionSlot::orchestrator("Default", "forge");
        let other = SessionSlot::thread("Default", "forge", "reviewer");
        session.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&seat), "precondition: the seat is cached");
        let (handle, _commands) = Workspace::testing_stub_handle();
        workspace.pool.lock().insert(
            seat.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::new(handle),
                account: forge_gateway::AccountKey("Stargate".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "pooled-with-task".to_owned(),
            },
        );
        let _teardown = workspace
            .mint_session_teardown(&seat)
            .expect("a pooled task's unanswered teardown signal");

        workspace.clear_vault_seat_approvals_after_failed_attempt(&seat);

        assert!(
            session.test_has_seat_approvals(&seat),
            "a pooled handle with an unanswered teardown keeps the seat's cached approvals",
        );
        assert!(
            session.test_has_item_approval(&seat, "item-1", Some("password")),
            "including the item entry it holds",
        );
        assert!(session.test_has_seat_approvals(&other), "and another seat is untouched");
    }

    /// **The fence re-check and the clear run under the pool lock.** A
    /// spawn registers its teardown signal, command sender and pool entry
    /// under that same lock, so holding it across both steps is what stops
    /// a replacement from registering between them.
    #[test]
    fn the_failed_attempt_clear_holds_the_pool_lock_across_fence_and_clear() {
        let (workspace, _rx) = Workspace::testing_stub();
        let session = unlocked_session();
        workspace.test_install_vault_session(Arc::clone(&session));
        let seat = SessionSlot::orchestrator("Default", "forge");
        let other = SessionSlot::thread("Default", "forge", "reviewer");
        session.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&other, "item-2", None, "rev-2");
        assert!(session.test_has_seat_approvals(&seat), "precondition: the seat is cached");
        let probed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let ws = Arc::clone(&workspace);
        let ran = Arc::clone(&probed);
        *workspace.vault_clear_probe.lock() = Some(Arc::new(move || {
            assert!(
                ws.pool.try_lock().is_none(),
                "the pool lock must stay held while the fence is re-checked and the clear runs",
            );
            ran.store(true, std::sync::atomic::Ordering::SeqCst);
        }));

        workspace.clear_vault_seat_approvals_after_failed_attempt(&seat);
        *workspace.vault_clear_probe.lock() = None;

        assert!(probed.load(std::sync::atomic::Ordering::SeqCst), "the probe ran inside the clear");
        assert!(
            !session.test_has_seat_approvals(&seat),
            "the unfenced seat's cached approvals clear",
        );
        assert!(
            !session.test_has_item_approval(&seat, "item-1", Some("password")),
            "and its item entry with them",
        );
        assert!(session.test_has_seat_approvals(&other), "another seat keeps its cached approvals");
    }

    /// **The failed-attempt record checks ownership under the pool lock.**
    /// A task still current by its teardown signal or its pooled handle
    /// records the attempt; a task owning neither records nothing.
    #[test]
    fn the_failed_attempt_record_requires_current_ownership() {
        let (workspace, _rx) = Workspace::testing_stub();
        let seat = SessionSlot::orchestrator("Default", "forge");
        let (handle, _commands) = Workspace::testing_stub_handle();
        let handle = Arc::new(handle);
        workspace.pool.lock().insert(
            seat.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::clone(&handle),
                account: forge_gateway::AccountKey("Stargate".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "current".to_owned(),
            },
        );
        let owner = workspace.mint_session_teardown(&seat).expect("a task's teardown signal");

        assert!(
            workspace.record_failed_pre_connect_attempt_if_current(&seat, Some(&owner), &handle),
            "the current task records its failed attempt by teardown signal",
        );
        assert!(workspace.take_failed_pre_connect_attempt(&seat), "the record is readable");
        assert!(
            workspace.record_failed_pre_connect_attempt_if_current(&seat, None, &handle),
            "a task with no signal of its own still records by pooled handle identity",
        );
        assert!(workspace.take_failed_pre_connect_attempt(&seat), "the second record is readable");

        let (other_handle, _other_commands) = Workspace::testing_stub_handle();
        let other_handle = Arc::new(other_handle);
        assert!(
            !workspace.record_failed_pre_connect_attempt_if_current(&seat, None, &other_handle),
            "a task owning neither the signal nor the pooled handle records nothing",
        );
        assert!(
            !workspace.take_failed_pre_connect_attempt(&seat),
            "and no failed-attempt record was left behind",
        );
    }

    /// **A superseded pre-connect task leaves no failed-attempt record for
    /// a heal resume to consume.** The successor's registration replaces the
    /// teardown signal and pooled handle and clears at registration; the
    /// predecessor's late record is refused under the pool lock, so the
    /// approvals the successor later caches survive the heal-resume
    /// registration that follows its connected-crash release.
    #[test]
    fn a_superseded_task_leaves_no_failed_attempt_to_clear_kept_approvals() {
        let (workspace, _rx) = Workspace::testing_stub();
        let session = unlocked_session();
        workspace.test_install_vault_session(Arc::clone(&session));
        let seat = SessionSlot::orchestrator("Default", "forge");
        session.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");

        let (predecessor_handle, _predecessor_commands) = Workspace::testing_stub_handle();
        let predecessor_handle = Arc::new(predecessor_handle);
        workspace.pool.lock().insert(
            seat.clone(),
            crate::workspace::PooledAgent {
                handle: Arc::clone(&predecessor_handle),
                account: forge_gateway::AccountKey("Stargate".to_owned()),
                permission_mode: None,
                registration: None,
                session_id: "failed-attempt-session".to_owned(),
            },
        );
        let predecessor_owner =
            workspace.mint_session_teardown(&seat).expect("a predecessor teardown signal");

        let (successor_handle, _successor_commands) = Workspace::testing_stub_handle();
        let successor_handle = Arc::new(successor_handle);
        let _successor_owner = {
            let mut pool = workspace.pool.lock();
            let successor_owner =
                workspace.mint_session_teardown(&seat).expect("a successor teardown signal");
            assert!(
                !workspace.take_failed_pre_connect_attempt(&seat),
                "precondition: the predecessor recorded nothing before the successor registered",
            );
            workspace.clear_vault_seat_approvals(&seat);
            pool.insert(
                seat.clone(),
                crate::workspace::PooledAgent {
                    handle: Arc::clone(&successor_handle),
                    account: forge_gateway::AccountKey("Stargate".to_owned()),
                    permission_mode: None,
                    registration: None,
                    session_id: "successor-session".to_owned(),
                },
            );
            successor_owner
        };

        // The successor connects and caches a read approval again.
        session.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
        assert!(session.test_has_seat_approvals(&seat), "precondition: the successor is cached");

        assert!(
            !workspace.record_failed_pre_connect_attempt_if_current(
                &seat,
                Some(&predecessor_owner),
                &predecessor_handle,
            ),
            "the superseded predecessor records no failed attempt",
        );
        assert!(
            !workspace.take_failed_pre_connect_attempt(&seat),
            "a later heal-resume registration consumes no stale record",
        );
        assert!(
            session.test_has_seat_approvals(&seat),
            "the successor's kept approvals survive the heal-resume registration",
        );
        assert!(
            session.test_has_item_approval(&seat, "item-1", Some("password")),
            "including the item entry it cached",
        );
    }

    /// Through `Workspace::dispatch`, the route a view's dock answer takes;
    /// and a click on a dock the core has already resolved is refused.
    #[tokio::test]
    async fn the_dock_answer_routes_to_the_registry_and_a_stale_one_is_refused() {
        let (workspace, _rx) = Workspace::testing_stub();
        let seat = SessionSlot::orchestrator("Default", "forge");
        let draft = VaultDraft::new(VaultTool::Get, "read the password for 'bank'");
        let (id, decision) = workspace.vault_asks.register(&seat, draft, false);
        let answer = VaultAskAnswer {
            decision: VaultAskDecision::Approve,
            master_password: None,
            two_factor: None,
            released: None,
        };

        workspace
            .dispatch(Command::RespondVaultAsk { key: seat.clone(), id, answer: answer.clone() })
            .expect("the dock answer routes to the workspace");
        assert_eq!(decision.await.expect("the held call answers"), answer);

        let refused = workspace.dispatch(Command::RespondVaultAsk { key: seat, id, answer });
        assert!(
            matches!(refused, Err(crate::protocol::DispatchError::NoVaultAskWaiting { .. })),
            "a stale dock must report why the answer did not land: {refused:?}",
        );
    }

    /// **Every one of the family's updates crosses to its own wire frame**,
    /// and the parked-call arm uses the answering send. An observer alone
    /// receives the frame and is reported as no answerer; the parking itself
    /// is pinned by the family's own test.
    #[test]
    fn the_family_updates_cross_to_their_wire_frames() {
        use crate::update_fanout::SubscriberRole;
        use forge_primitives::vault::{
            VaultAskEnding, VaultBatchDraft, VaultBatchItem, VaultDraft, VaultTool,
        };

        let updates = UpdateFanout::default();
        let seq: Arc<Mutex<HashMap<SessionSlot, u64>>> = Arc::new(Mutex::new(HashMap::new()));
        let ports = VaultPorts::new(updates.clone(), seq);
        let key = SessionSlot::orchestrator("Default", "forge");
        let draft = VaultDraft::new(VaultTool::Get, "read the password for 'bank'");

        let mut observer = updates.subscribe(SubscriberRole::Observing);
        assert!(
            !ports
                .emit(VaultUpdate::AskPending { key: key.clone(), draft: Box::new(draft.clone()) }),
            "an observer alone cannot answer a parked call",
        );
        // The frame still reaches the observer - it draws no dock, and the
        // report says none took it.
        assert!(observer.try_recv().is_ok(), "the observer still sees the ask was raised");

        let batch_draft = VaultBatchDraft::new(vec![VaultBatchItem::from_draft(&draft)]);
        assert!(
            !ports.emit(VaultUpdate::BatchAskPending {
                key: key.clone(),
                draft: Box::new(batch_draft.clone()),
            }),
            "an observer alone cannot answer a parked batch",
        );
        assert!(observer.try_recv().is_ok(), "the observer still sees the batch was raised");

        let mut answerer = updates.subscribe(SubscriberRole::Answering);
        assert!(
            ports
                .emit(VaultUpdate::AskPending { key: key.clone(), draft: Box::new(draft.clone()) }),
            "an answering subscriber makes the call answerable",
        );
        match std::sync::Arc::unwrap_or_clone(answerer.try_recv().expect("the card").update) {
            SessionUpdate::VaultAskPending { key: got, draft: got_draft } => {
                assert_eq!(got, key, "the card is addressed to the seat that asked");
                assert_eq!(got_draft.id, draft.id);
            }
            other => panic!("the parked call crossed as {other:?}"),
        }

        assert!(
            ports.emit(VaultUpdate::BatchAskPending {
                key: key.clone(),
                draft: Box::new(batch_draft.clone()),
            }),
            "an answering subscriber makes the parked batch answerable",
        );
        match std::sync::Arc::unwrap_or_clone(answerer.try_recv().expect("the batch card").update) {
            SessionUpdate::VaultBatchAskPending { key: got, draft: got_draft } => {
                assert_eq!(got, key, "the batch card is addressed to the seat that asked");
                assert_eq!(got_draft.id, batch_draft.id);
                assert_eq!(got_draft.actions.len(), 1);
            }
            other => panic!("the parked batch crossed as {other:?}"),
        }

        assert!(ports.emit(VaultUpdate::AskResolved {
            key: key.clone(),
            id: draft.id,
            ending: VaultAskEnding::Approved,
        }));
        match std::sync::Arc::unwrap_or_clone(answerer.try_recv().expect("the ending").update) {
            SessionUpdate::VaultAskResolved { key: got, id, ending } => {
                assert_eq!(got, key);
                assert_eq!(id, draft.id);
                assert_eq!(ending, VaultAskEnding::Approved);
            }
            other => panic!("the settlement crossed as {other:?}"),
        }

        assert!(ports.emit(VaultUpdate::LockChanged { locked: true }));
        match std::sync::Arc::unwrap_or_clone(answerer.try_recv().expect("the lock").update) {
            SessionUpdate::VaultLockChanged { locked } => assert!(locked),
            other => panic!("the lock crossed as {other:?}"),
        }

        assert!(ports.emit(VaultUpdate::Rotated {
            refresh_token: zeroize::Zeroizing::new("next".to_owned()),
        }));
        match std::sync::Arc::unwrap_or_clone(answerer.try_recv().expect("the rotation").update) {
            SessionUpdate::VaultRotated { refresh_token } => assert_eq!(refresh_token, "next"),
            other => panic!("the rotation crossed as {other:?}"),
        }
    }

    /// **A claim's Debug never carries the token.** The claim crosses the
    /// transport and lands in logs; the refresh token is a secret, and the
    /// hand-written Debug is the one thing between it and a log line.
    #[test]
    fn a_claim_debug_redacts_the_token() {
        let claim =
            VaultClaim { refresh_token: Some(zeroize::Zeroizing::new("token-secret".to_owned())) };
        let text = format!("{claim:?}");
        assert!(!text.contains("token-secret"), "the token reached Debug: {text}");
        assert!(text.contains("[redacted]"), "the redaction is visible: {text}");
    }

    /// **An evaluate answer is read by its result block, never its
    /// dressing**, and no fill refusal carries page text: the dressing holds
    /// the script, and the script holds the secret.
    #[test]
    fn an_evaluate_answer_is_read_by_its_result_block() {
        // The pinned driver JSON-encodes its evaluate result: a function that
        // answers a string crosses as the quoted block.
        let dressed = "### Result\n\"https://bank.example\"\n### Ran Playwright code\nawait page.evaluate('() => location.origin');";
        assert_eq!(evaluate_string(dressed), "https://bank.example");
        // A plain driver that answers no dressing and no quoting still reads.
        assert_eq!(evaluate_string("filled"), "filled");
        // A non-string result is left as the block, never decoded away.
        assert_eq!(evaluate_string("### Result\nnull\n### Ran Playwright code"), "null");

        let filled = "### Result\n\"filled\"\n### Ran Playwright code\n(el) => { setter.call(el, \"hunter2\") }";
        assert!(fill_sentinel(filled).is_ok());

        let moved =
            "### Result\n\"origin moved\"\n### Ran Playwright code\n(el) => { \"hunter2\" }";
        let refused = fill_sentinel(moved).expect_err("a moved origin refuses");
        assert_eq!(refused, "the tab's origin changed; nothing was typed");
        assert!(!refused.contains("hunter2"), "the refusal never carries the script: {refused}");

        let other =
            "### Result\n\"something else\"\n### Ran Playwright code\n(el) => { \"hunter2\" }";
        let refused = fill_sentinel(other).expect_err("an unknown answer refuses");
        assert_eq!(refused, "the page did not take the value");
        assert!(!refused.contains("hunter2"), "{refused}");
    }

    /// A browser host whose evaluate answers whatever the test set, so the
    /// vault host's own parse and refusal mapping run through the real seam.
    struct FakeBrowser {
        answer: parking_lot::Mutex<Result<String, String>>,
        calls: parking_lot::Mutex<Vec<serde_json::Value>>,
    }

    impl FakeBrowser {
        fn answering(text: &str) -> Arc<Self> {
            Arc::new(Self {
                answer: parking_lot::Mutex::new(Ok(text.to_owned())),
                calls: parking_lot::Mutex::new(Vec::new()),
            })
        }

        fn failing(why: &str) -> Arc<Self> {
            Arc::new(Self {
                answer: parking_lot::Mutex::new(Err(why.to_owned())),
                calls: parking_lot::Mutex::new(Vec::new()),
            })
        }
    }

    #[async_trait::async_trait]
    impl crate::browser::BrowserHost for FakeBrowser {
        async fn call(
            &self,
            _seat: &SessionSlot,
            tool: &str,
            args: serde_json::Value,
        ) -> Result<Vec<forge_primitives::browser::BrowserPart>, String> {
            assert_eq!(tool, "browser_evaluate");
            self.calls.lock().push(args);
            match &*self.answer.lock() {
                Ok(text) => {
                    Ok(vec![forge_primitives::browser::BrowserPart::Text { text: text.clone() }])
                }
                Err(why) => Err(why.clone()),
            }
        }

        async fn attach(
            &self,
            _viewer: u64,
            _seat: &SessionSlot,
            _tab: Option<u16>,
        ) -> Result<crate::browser::BrowserAttachment, String> {
            Err("unused".to_owned())
        }
        async fn detach(&self, _viewer: u64) {}
        async fn input(
            &self,
            _profile: &str,
            _tab: u16,
            _viewer: u64,
            _seq: u64,
            _event: &forge_primitives::browser::BrowserInputEvent,
        ) -> Result<(), String> {
            Err("unused".to_owned())
        }
        async fn answer_files(
            &self,
            _profile: &str,
            _tab: u16,
            _id: u64,
            _files: Vec<forge_primitives::browser::BrowserUpload>,
        ) -> Result<(), String> {
            Err("unused".to_owned())
        }
        async fn take_control(
            &self,
            _profile: &str,
            _tab: u16,
            _viewer: u64,
        ) -> Result<(), String> {
            Err("unused".to_owned())
        }
        async fn resize(
            &self,
            _profile: &str,
            _tab: u16,
            _viewer: u64,
            _width: u32,
            _height: u32,
            _scale: f64,
        ) {
        }
        async fn release_control(&self, _profile: &str, _tab: u16, _viewer: u64) {}
        async fn nav(
            &self,
            _profile: &str,
            _tab: u16,
            _viewer: u64,
            _back: bool,
        ) -> Result<forge_primitives::browser::BrowserNavState, String> {
            Err("unused".to_owned())
        }
        async fn nav_state(
            &self,
            _profile: &str,
            _tab: u16,
        ) -> Option<forge_primitives::browser::BrowserNavState> {
            None
        }
        async fn tabs(
            &self,
            _seat: &SessionSlot,
        ) -> Result<forge_primitives::browser::BrowserTabList, String> {
            Err("unused".to_owned())
        }
        async fn tab_stream(
            &self,
            _seat: &SessionSlot,
        ) -> Result<tokio::sync::watch::Receiver<forge_primitives::browser::BrowserTabList>, String>
        {
            Err("unused".to_owned())
        }
        async fn sweep_sessions(&self, _seats: &[SessionSlot], _generation: u64) {}
        async fn replace_seat(&self, _seat: &SessionSlot) {}
        fn session_ended(&self, _seat: &SessionSlot) {}
        async fn hand_off_started(
            &self,
            _seat: &SessionSlot,
            _target: &str,
        ) -> Result<u16, String> {
            Err("unused".to_owned())
        }
        async fn hand_off_finished(&self, _seat: &SessionSlot, _tab: u16) {}
        async fn warm(&self, _seat: &SessionSlot) {}
        async fn stop(&self) -> Vec<String> {
            Vec::new()
        }
    }

    /// **The fill host reads the dressed result and types with the origin**
    /// the card approved, in one evaluate call.
    #[tokio::test]
    async fn the_fill_host_reads_the_result_block_and_types_with_the_origin() {
        let (workspace, _rx) = Workspace::testing_stub();
        let host = FakeBrowser::answering(
            "### Result\n\"https://bank.example\"\n### Ran Playwright code\nawait page.evaluate('() => location.origin');",
        );
        workspace.install_browser_host(host.clone());
        let seat = SessionSlot::orchestrator("TestOrg", "proj");

        assert_eq!(
            workspace.browser_origin(&seat).await.expect("the origin parses"),
            "https://bank.example",
        );

        *host.answer.lock() = Ok(
            "### Result\n\"filled\"\n### Ran Playwright code\n(el) => { setter.call(el, \"hunter2\") }"
                .to_owned(),
        );
        workspace
            .browser_fill(&seat, Some("#password"), "hunter2", "https://bank.example")
            .await
            .expect("the fill lands");

        let args = host.calls.lock().last().cloned().expect("the fill's call");
        let function = args["function"].as_str().expect("a function");
        assert!(
            function.contains("location.origin !=="),
            "the typing call carries the origin comparison itself: {function}"
        );
        assert!(function.contains("https://bank.example"), "the expected origin rides the call");
        assert!(function.contains("hunter2"), "the value rides the call's arguments");
        assert_eq!(args["target"], "#password", "the selector rides the call");
    }

    /// **A failed page call answers a fixed sentence.** The driver's failure
    /// text can carry the script it ran, and the script holds the value.
    #[tokio::test]
    async fn a_fill_call_failure_never_carries_the_page_text() {
        let (workspace, _rx) = Workspace::testing_stub();
        let host =
            FakeBrowser::failing("page.evaluate: Error: setter.call(el, \"hunter2\") failed");
        workspace.install_browser_host(host);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");

        let refused = workspace
            .browser_fill(&seat, None, "hunter2", "https://bank.example")
            .await
            .expect_err("the call failed");

        assert_eq!(refused, "the page did not take the value; nothing was typed");
        assert!(!refused.contains("hunter2"), "{refused}");
    }

    /// **A browser failure's own words ride the origin refusal.** A missing
    /// host and a driver error are told apart instead of both reading as a
    /// tab with no origin.
    #[tokio::test]
    async fn a_browser_failure_names_its_reason_in_the_origin_refusal() {
        let (workspace, _rx) = Workspace::testing_stub();
        let host = FakeBrowser::failing("the browser host is not installed");
        workspace.install_browser_host(host);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");

        let refused = workspace.browser_origin(&seat).await.expect_err("the read failed");
        assert!(refused.contains("the browser host is not installed"), "{refused}");
    }

    /// A tab that moved between the card and the typing types nothing.
    #[tokio::test]
    async fn a_moved_origin_refuses_with_its_own_sentence() {
        let (workspace, _rx) = Workspace::testing_stub();
        let host = FakeBrowser::answering(
            "### Result\n\"origin moved\"\n### Ran Playwright code\n(el) => { \"hunter2\" }",
        );
        workspace.install_browser_host(host);
        let seat = SessionSlot::orchestrator("TestOrg", "proj");

        let refused = workspace
            .browser_fill(&seat, None, "hunter2", "https://bank.example")
            .await
            .expect_err("the origin moved");

        assert_eq!(refused, "the tab's origin changed; nothing was typed",);
    }

    /// The production clients are the ones the vault session uses, and they
    /// refuse a plaintext URL before touching the network.
    #[tokio::test]
    async fn production_client_is_https_only() {
        use std::time::Duration;

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let client = production_client(&format!("http://{address}")).expect("clients build");
        let error = client.prelogin("hi@example.com").await.expect_err("https only");
        assert!(matches!(error, VaultError::Http(_)), "{error}");
        assert!(
            tokio::time::timeout(Duration::from_millis(100), listener.accept()).await.is_err(),
            "no http request was made",
        );
    }
}
