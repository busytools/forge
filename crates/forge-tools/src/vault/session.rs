//! The process-wide vault session and its audit.
//!
//! One `VaultSession` per forge process, built from `[vault]` at boot and
//! swapped on a reload that changes the section. The host holds the
//! singleton; this module owns its type, its tokens and its derived keys.
//! A call the server rejects with 401 tries the refresh token, and only a
//! failed refresh locks the session and makes the next held call ask for
//! the master password. `[vault] idle_minutes`, when set, locks an unused
//! session on its first read after the bound.
//!
//! The master password never enters this struct. It arrives with one answer,
//! is used to derive the master key, and is zeroized before the answer is
//! dropped.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use forge_primitives::SessionSlot;
use forge_primitives::vault::{VaultReleased, VaultTool};
use serde_json::Value;
use zeroize::{Zeroize, Zeroizing};

use crate::vault::cache::ApprovalCache;
#[cfg(any(test, feature = "testing"))]
use crate::vault::cache::{CacheKey, ItemRevision, ValidationFact};
use crate::vault::crypto::{self, Unlocked};
use crate::vault::models::{Prelogin, SyncData, TokenResponse, TwoFactorCode};
use crate::vault::{VaultClient, VaultEmit, VaultError, VaultUpdate};

/// The validated `[vault]` section.
#[derive(Clone, PartialEq, Eq)]
pub struct VaultConfig {
    pub url: String,
    pub email: String,
    /// `None` when `idle_minutes` is unset: no idle lock.
    pub idle_minutes: Option<u64>,
}

/// Hand-written because the email is the account's identity and the salt the
/// master key derives with.
impl std::fmt::Debug for VaultConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("VaultConfig")
            .field("url", &self.url)
            .field("email", &"[redacted]")
            .field("idle_minutes", &self.idle_minutes)
            .finish()
    }
}

/// The access and refresh tokens one unlock produced.
struct Tokens {
    access: String,
    refresh: Option<String>,
}

impl Drop for Tokens {
    fn drop(&mut self) {
        self.access.zeroize();
        if let Some(refresh) = &mut self.refresh {
            refresh.zeroize();
        }
    }
}

/// The session's live half: the tokens and the derived keys, or neither.
#[derive(Default)]
struct SessionState {
    tokens: Option<Tokens>,
    keys: Option<std::sync::Arc<Unlocked>>,
}

/// One process-wide Vaultwarden session.
pub struct VaultSession {
    client: VaultClient,
    email: String,
    state: parking_lot::RwLock<SessionState>,
    /// Serializes unlocks, so two parked cards that both carry a password
    /// cannot race: the first wins and the second reads an unlocked session.
    unlock_gate: tokio::sync::Mutex<()>,
    /// How many callers are waiting on the unlock gate. Test-only, so a
    /// queued test waits on the observable gate state rather than a fixed
    /// yield count.
    #[cfg(any(test, feature = "testing"))]
    unlock_waiters: std::sync::atomic::AtomicUsize,
    /// Serializes refreshes. A rotating refresh token is spent once, so two
    /// concurrent 401s must not both redeem it; the second reads the token
    /// the first stored.
    refresh_gate: tokio::sync::Mutex<()>,
    /// Where a rotation is announced: the enrolment blobs hold the old token
    /// and the client that owns one rewrites it from this.
    emit: Arc<dyn VaultEmit>,
    /// The configured idle bound in minutes, or `None` for no idle lock.
    idle_minutes: Option<u64>,
    /// When the session was last used, for the idle clock. **Wall clock, not
    /// `Instant`**: a monotonic clock stops while the machine sleeps, so an
    /// overnight lid-close would never reach the bound.
    last_used: parking_lot::Mutex<Option<std::time::SystemTime>>,
    /// Bumped by every lock, so an unlock whose network work was overtaken by
    /// a lock does not install its keys under it.
    lock_generation: std::sync::atomic::AtomicU64,
    /// The private directory a reveal writes its plaintext into. Cleared on
    /// lock and removed when the session ends; the last handle's drop is the
    /// process's own cleanup.
    reveal: Arc<crate::vault::reveal::RevealDir>,
    audit: Option<VaultAudit>,
    /// The per-seat read-approval cache; cleared by every lock and rebuilt
    /// empty with the session on a `[vault]` reload.
    approval_cache: ApprovalCache,
}

/// Counts a caller as a waiter across `unlock_gate.lock().await`, including
/// a future dropped before the gate is acquired: the count falls when the
/// guard drops, so a cancelled waiter cannot leak it.
#[cfg(any(test, feature = "testing"))]
struct UnlockWaiter<'a> {
    waiters: &'a std::sync::atomic::AtomicUsize,
}

#[cfg(any(test, feature = "testing"))]
impl<'a> UnlockWaiter<'a> {
    fn new(waiters: &'a std::sync::atomic::AtomicUsize) -> Self {
        waiters.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Self { waiters }
    }
}

#[cfg(any(test, feature = "testing"))]
impl Drop for UnlockWaiter<'_> {
    fn drop(&mut self) {
        self.waiters.fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
    }
}

impl VaultSession {
    /// Build the session's audit around a client the host built. The audit
    /// path is `<app-support>/vault/audit-<store-key>.jsonl`; a missing
    /// app-support dir leaves the session usable and the audit off.
    pub fn with_client(
        config: &VaultConfig,
        app_support: Option<&Path>,
        store_key: &str,
        client: VaultClient,
        emit: Arc<dyn VaultEmit>,
    ) -> Result<Self, VaultError> {
        let audit = app_support.and_then(|base| match VaultAudit::new(base, store_key) {
            Ok(audit) => Some(audit),
            Err(error) => {
                tracing::warn!(
                    event_name = "vault_audit_open_failed",
                    path = %base.join("vault").display(),
                    %error,
                    "the vault audit could not be opened; operations will not be recorded"
                );
                None
            }
        });
        Ok(Self {
            client,
            email: config.email.clone(),
            state: parking_lot::RwLock::new(SessionState::default()),
            unlock_gate: tokio::sync::Mutex::new(()),
            #[cfg(any(test, feature = "testing"))]
            unlock_waiters: std::sync::atomic::AtomicUsize::new(0),
            refresh_gate: tokio::sync::Mutex::new(()),
            emit,
            idle_minutes: config.idle_minutes,
            last_used: parking_lot::Mutex::new(None),
            lock_generation: std::sync::atomic::AtomicU64::new(0),
            reveal: Arc::new(crate::vault::reveal::RevealDir::new()),
            audit,
            approval_cache: ApprovalCache::default(),
        })
    }

    /// The private directory a reveal writes into, shared with the facade
    /// that serves the tool call.
    pub(crate) fn reveal(&self) -> &Arc<crate::vault::reveal::RevealDir> {
        &self.reveal
    }

    /// The per-seat read-approval cache.
    pub(crate) fn approvals(&self) -> &ApprovalCache {
        &self.approval_cache
    }

    /// The generation a cache entry or an unlock grant must carry to be used
    /// or recorded. Every lock bumps it before clearing the session, so a
    /// proof that held an older generation is stale.
    pub fn approval_generation(&self) -> u64 {
        self.lock_generation.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// The number of callers currently waiting to acquire the unlock gate.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_unlock_waiters(&self) -> usize {
        self.unlock_waiters.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Clear the seat's cached read approvals on any seat release: a despawn,
    /// a close, a cascade, or a failed transition. Also cleared on a failed
    /// spawn or heal attempt before the seat connects, but only when no live
    /// replacement already owns the slot. `/new` and `/resume` on a live seat
    /// keep them. A connected occupant's crash exit keeps them while a heal is
    /// pending and clears them when forge will not heal the death (healing
    /// off, a seat that cannot be healed, attempts used up, or the seat's
    /// project no longer configured), only while the dying task still owns
    /// the slot; a stale death from a superseded task and a stopped seat's
    /// death clear nothing. A fresh same-label spawn after a crash clears
    /// them.
    pub fn clear_seat_approvals(&self, seat: &SessionSlot) {
        self.approval_cache.clear_seat(seat);
    }

    /// Clear what an item write can invalidate: that item's entries across
    /// every seat and every search.
    #[cfg(test)]
    pub(crate) fn invalidate_item_write(&self, item_id: &str) {
        self.approval_cache.clear_item_and_searches(item_id);
    }

    /// Clear what a create can invalidate: every search.
    #[cfg(test)]
    pub(crate) fn invalidate_create_write(&self) {
        self.approval_cache.clear_searches();
    }

    /// Clear what a folder write can invalidate: searches and folder lists.
    #[cfg(test)]
    pub(crate) fn invalidate_folder_write(&self) {
        self.approval_cache.clear_folders();
    }

    /// The idle bound the config set.
    pub fn idle_minutes(&self) -> Option<u64> {
        self.idle_minutes
    }

    /// Whether the derived keys are absent. A session that has never
    /// unlocked, one whose refresh failed and one past its idle bound all
    /// read locked.
    pub fn is_locked(&self) -> bool {
        self.lock_if_idle();
        self.state.read().keys.is_none()
    }

    /// Lock a session that has gone unused past its configured bound. The
    /// clock is read here rather than kept by a timer, so the lock lands on
    /// the first touch after the bound - and a session nothing touches is
    /// never read unlocked by anyone.
    fn lock_if_idle(&self) {
        let Some(minutes) = self.idle_minutes else { return };
        if self.state.read().keys.is_none() {
            return;
        }
        // A clock that moved backwards (an NTP step, a manual change) reads as
        // no time passed rather than as an instant lock.
        let Some(elapsed) = self
            .last_used
            .lock()
            .as_ref()
            .and_then(|stamp| std::time::SystemTime::now().duration_since(*stamp).ok())
        else {
            return;
        };
        if elapsed >= std::time::Duration::from_secs(minutes.saturating_mul(60)) {
            tracing::info!(
                event_name = "vault_idle_locked",
                minutes,
                "the vault session passed its idle bound and locked itself"
            );
            self.lock_with("idle");
        }
    }

    /// Stamp a use of the session, for the idle clock.
    fn touch(&self) {
        *self.last_used.lock() = Some(std::time::SystemTime::now());
    }

    /// **The refresh token the session holds now**, for a claimed
    /// connection's catch-up: a device that was offline across a rotation
    /// reseals its blob from this. A secret, so the copy is `Zeroizing` and
    /// the caller drops it once it is sent; no store keeps it.
    pub fn current_refresh_token(&self) -> Option<Zeroizing<String>> {
        self.lock_if_idle();
        self.state
            .read()
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.refresh.clone())
            .filter(|token| !token.is_empty())
            .map(Zeroizing::new)
    }

    /// The unlocked keys. A caller that needs crypto reads these; a locked
    /// session returns its own error rather than an option a caller forgets.
    pub(crate) fn keys(&self) -> Result<std::sync::Arc<Unlocked>, VaultError> {
        self.lock_if_idle();
        let keys = self.state.read().keys.clone().ok_or(VaultError::Locked)?;
        self.touch();
        Ok(keys)
    }

    /// The material a client wraps to enrol this device: the current refresh
    /// token and the account's user key, base64 - or `None` when the session
    /// holds no tokens or keys, and when it holds no refresh token, because a
    /// blob built on material that cannot refresh is a shortcut to nothing.
    ///
    /// A read like any other: past the idle bound it answers `None` without
    /// reviving the clock, and an answer inside the bound does not stamp it
    /// either, so polling for material cannot extend the idle window.
    pub fn enrolment_material(&self) -> Option<VaultReleased> {
        self.lock_if_idle();
        let state = self.state.read();
        let keys = state.keys.as_ref()?;
        let tokens = state.tokens.as_ref()?;
        let refresh = tokens.refresh.as_deref().filter(|token| !token.is_empty())?;
        let material = VaultReleased {
            refresh_token: refresh.to_owned(),
            user_key: keys.user_key.to_base64().to_string(),
        };
        drop(state);
        tracing::info!(
            event_name = "vault_enrolment_material_released",
            "a client took the session's enrolment material"
        );
        self.audit_event("enrolment_material_released", serde_json::json!({}));
        Some(material)
    }

    /// Tell every view the refresh token rotated. The token is a secret: it
    /// rides the live socket for the client that owns an enrolment to rewrite
    /// its blob, and no store keeps it. The audit records that it happened,
    /// never the token.
    fn announce_rotation(&self, refresh_token: &str) {
        let _ = self.emit.emit(VaultUpdate::Rotated {
            refresh_token: zeroize::Zeroizing::new(refresh_token.to_owned()),
        });
        self.audit_event("token_rotation", serde_json::json!({}));
    }

    /// One unlock, recorded by its door and its outcome. A failure's class
    /// is recorded, never its message, which can carry a server body.
    fn audit_unlock<T>(&self, door: &str, result: &Result<T, VaultError>) {
        match result {
            Ok(_) => {
                self.audit_event("unlock", serde_json::json!({ "door": door, "outcome": "ok" }));
            }
            Err(error) => self.audit_event(
                "unlock",
                serde_json::json!({
                    "door": door,
                    "outcome": "failed",
                    "reason": reason_class(error),
                }),
            ),
        }
    }

    /// Record an unlock attempt that ran past `UNLOCK_BOUND` without an
    /// answer: its door and the timeout reason, never a secret.
    pub fn record_unlock_timeout(&self, door: &str) {
        self.audit_event(
            "unlock",
            serde_json::json!({ "door": door, "outcome": "failed", "reason": "timeout" }),
        );
    }

    /// Derive the master key and unlock the account, storing the tokens and
    /// the user/private/organization keys. Idempotent: a session another
    /// card already unlocked is left alone.
    pub(crate) async fn unlock(
        &self,
        password: &str,
        two_factor: Option<&str>,
    ) -> Result<(), VaultError> {
        let result = self.unlock_held(password, two_factor).await;
        self.audit_unlock("password", &result);
        result
    }

    /// The held-card door with the gate held: an open session is left alone,
    /// so this path proves nothing and grants nothing.
    async fn unlock_held(
        &self,
        password: &str,
        two_factor: Option<&str>,
    ) -> Result<(), VaultError> {
        let _gate = self.unlock_gate.lock().await;
        if !self.is_locked() {
            return Ok(());
        }
        self.unlock_locked(password, two_factor).await.map(|_| ())
    }

    /// One locked-session unlock with the gate held: capture the generation,
    /// do the network work, and install the keys only if no lock overtook it.
    /// The returned generation is the one the proof held at.
    async fn unlock_locked(
        &self,
        password: &str,
        two_factor: Option<&str>,
    ) -> Result<u64, VaultError> {
        let generation = self.lock_generation.load(std::sync::atomic::Ordering::SeqCst);

        let (master_key, mut token) = self.password_login(password, two_factor).await?;
        let sync = self.client.sync(&token.access_token).await?;
        let unlocked =
            crypto::unlock(&token, &master_key, &sync.profile).map_err(VaultError::Crypto)?;
        if !unlocked.failed_orgs.is_empty() {
            tracing::warn!(
                event_name = "vault_org_keys_unavailable",
                orgs = ?unlocked.failed_orgs,
                "organization keys were not unlocked; their items are refused until the next unlock"
            );
        }

        let mut state = self.state.write();
        if self.lock_generation.load(std::sync::atomic::Ordering::SeqCst) != generation {
            // **A lock overtook this unlock**: the person pressed lock, or the
            // idle bound fired, while the network work was out. Installing
            // the keys now would undo that lock.
            return Err(VaultError::Locked);
        }
        state.tokens = Some(Tokens {
            access: std::mem::take(&mut token.access_token),
            refresh: token.refresh_token.take(),
        });
        state.keys = Some(std::sync::Arc::new(unlocked));
        drop(state);
        self.touch();
        let _ = self.emit.emit(VaultUpdate::LockChanged { locked: false });
        Ok(generation)
    }

    /// The identity server's password login, shared by a locked unlock and
    /// the already-unlocked verification: prelogin, derive the master key
    /// and hash it with the password, log in, and map the identity door's
    /// own refusal (400 or 401) to [`VaultError::LoginRefused`].
    ///
    /// **Only the login's own refusal is retypeable.** The identity door
    /// answers 400 or 401 for a wrong password or a 2FA code it will not
    /// take (`401` reaches here as `Unauthorized`), and that alone comes
    /// back as `LoginRefused`, so a held card can ask again. A refusal from
    /// the prelogin or a later sync is a different failure and keeps its own
    /// class. Every failure drops the token through its `Drop`, which wipes
    /// the access and refresh tokens and the wrapped keys.
    async fn password_login(
        &self,
        password: &str,
        two_factor: Option<&str>,
    ) -> Result<(bitwarden_crypto::MasterKey, TokenResponse), VaultError> {
        let prelogin: Prelogin = self.client.prelogin(&self.email).await?;
        // `bitwarden-crypto`'s `MasterKey` has no public zeroize; it is
        // dropped as soon as the user and private keys are unwrapped.
        let master_key = crypto::derive_master_key(password, &self.email, &prelogin)
            .map_err(VaultError::Crypto)?;
        let hash = Zeroizing::new(crypto::master_password_hash(&master_key, password));
        let mut two_factor =
            two_factor.map(|token| TwoFactorCode { token: token.to_owned(), provider: 0 });
        let login = self.client.login_password(&self.email, &hash, two_factor.as_ref()).await;
        if let Some(code) = &mut two_factor {
            code.token.zeroize();
        }
        let token = login.map_err(|error| match error {
            VaultError::Api { status: 400, .. } | VaultError::Unauthorized => {
                VaultError::LoginRefused
            }
            other => other,
        })?;
        Ok((master_key, token))
    }

    /// The direct unlock's password door: the master password with the
    /// optional 2FA code. **The strings are taken by value and zeroized
    /// here**, because this crate owns the secret discipline the held-call
    /// path already keeps.
    ///
    /// The gate is taken before the branch: a locked session opens exactly as
    /// the held-call door does, and an already-unlocked session verifies this
    /// caller's password at the identity server under the same gate. A wrong
    /// password answers `LoginRefused`, so a caller cannot claim an unlock it
    /// never proved. `Ok` carries the lock generation the proof held at; a
    /// lock that moved the generation during the network work answers
    /// `Locked`.
    pub async fn unlock_with_password(
        &self,
        password: String,
        two_factor: Option<String>,
    ) -> Result<u64, VaultError> {
        let password = Zeroizing::new(password);
        let two_factor = two_factor.map(Zeroizing::new);
        let two_factor = two_factor.as_deref().map(String::as_str).filter(|code| !code.is_empty());
        let result = self.unlock_password_gated(password.as_str(), two_factor).await;
        self.audit_unlock("password", &result);
        result
    }

    async fn unlock_password_gated(
        &self,
        password: &str,
        two_factor: Option<&str>,
    ) -> Result<u64, VaultError> {
        #[cfg(any(test, feature = "testing"))]
        let waiter = UnlockWaiter::new(&self.unlock_waiters);
        let _gate = self.unlock_gate.lock().await;
        #[cfg(any(test, feature = "testing"))]
        drop(waiter);
        if self.is_locked() {
            return self.unlock_locked(password, two_factor).await;
        }
        let generation = self.lock_generation.load(std::sync::atomic::Ordering::SeqCst);
        let verified = self.verify_password(password, two_factor).await;
        if self.lock_generation.load(std::sync::atomic::Ordering::SeqCst) != generation
            || self.is_locked()
        {
            return Err(VaultError::Locked);
        }
        verified.map(|()| generation)
    }

    /// Verify a master password without touching the session: the same
    /// prelogin, derive and login an unlock runs, and the returned token is
    /// dropped (its `Drop` wipes it). `Ok` only when the identity server
    /// accepted the credentials.
    async fn verify_password(
        &self,
        password: &str,
        two_factor: Option<&str>,
    ) -> Result<(), VaultError> {
        let (_, token) = self.password_login(password, two_factor).await?;
        drop(token);
        Ok(())
    }

    /// The direct unlock's gesture door: material a client released through
    /// its platform authenticator.
    ///
    /// The gate is taken before the branch: a locked session redeems the
    /// material exactly as the held-call door does, and an already-unlocked
    /// session verifies this caller's own material under the same gate. It
    /// must match the session's own held refresh token and user key, or the
    /// door refuses with [`VaultError::ReleaseRefused`]. `Ok` carries the
    /// lock generation the proof held at; a lock that moved it answers
    /// `Locked`.
    pub async fn unlock_with_released(&self, released: VaultReleased) -> Result<u64, VaultError> {
        let result = self.unlock_released_gated(&released.refresh_token, &released.user_key).await;
        self.audit_unlock("released", &result);
        result
    }

    async fn unlock_released_gated(
        &self,
        refresh_token: &str,
        user_key: &str,
    ) -> Result<u64, VaultError> {
        #[cfg(any(test, feature = "testing"))]
        let waiter = UnlockWaiter::new(&self.unlock_waiters);
        let _gate = self.unlock_gate.lock().await;
        #[cfg(any(test, feature = "testing"))]
        drop(waiter);
        if self.is_locked() {
            return self.unlock_released_locked(refresh_token, user_key).await;
        }
        let generation = self.lock_generation.load(std::sync::atomic::Ordering::SeqCst);
        let verified = self.verify_released_unlocked(refresh_token, user_key);
        if self.lock_generation.load(std::sync::atomic::Ordering::SeqCst) != generation
            || self.is_locked()
        {
            return Err(VaultError::Locked);
        }
        verified.map(|()| generation)
    }

    /// Whether released material matches the session's own held state: the
    /// current refresh token (present and non-empty) and the account's user
    /// key base64. Answered without touching the session.
    fn verify_released_unlocked(
        &self,
        refresh_token: &str,
        user_key: &str,
    ) -> Result<(), VaultError> {
        let state = self.state.read();
        let held_refresh = state
            .tokens
            .as_ref()
            .and_then(|tokens| tokens.refresh.as_deref())
            .filter(|token| !token.is_empty());
        let held_user_key =
            state.keys.as_ref().map(|keys| Zeroizing::new(keys.user_key.to_base64().to_string()));
        let (Some(held_refresh), Some(held_user_key)) = (held_refresh, held_user_key) else {
            return Err(VaultError::ReleaseRefused);
        };
        let matches = constant_time_eq(held_refresh.as_bytes(), refresh_token.as_bytes())
            && constant_time_eq(held_user_key.as_bytes(), user_key.as_bytes());
        if matches { Ok(()) } else { Err(VaultError::ReleaseRefused) }
    }

    /// Unlock from material a client released through its platform
    /// authenticator: the enrolment's refresh token and the account's user
    /// key.
    ///
    /// The destination is the password unlock's - a token, a sync and the
    /// held keys - without the master password crossing on this start. The
    /// server cannot prove the released user key (client-side enforcement is
    /// the design); a wrong one fails when the private key will not unwrap.
    /// Idempotent like [`Self::unlock`]: a session another card unlocked is
    /// left alone.
    pub(crate) async fn unlock_released(
        &self,
        refresh_token: &str,
        user_key: &str,
    ) -> Result<(), VaultError> {
        let result = self.unlock_released_held(refresh_token, user_key).await;
        self.audit_unlock("released", &result);
        result
    }

    /// The held-card gesture door with the gate held: an open session is left
    /// alone, so this path proves nothing and grants nothing.
    async fn unlock_released_held(
        &self,
        refresh_token: &str,
        user_key: &str,
    ) -> Result<(), VaultError> {
        #[cfg(any(test, feature = "testing"))]
        let waiter = UnlockWaiter::new(&self.unlock_waiters);
        let _gate = self.unlock_gate.lock().await;
        #[cfg(any(test, feature = "testing"))]
        drop(waiter);
        if !self.is_locked() {
            return Ok(());
        }
        self.unlock_released_locked(refresh_token, user_key).await.map(|_| ())
    }

    async fn unlock_released_locked(
        &self,
        refresh_token: &str,
        user_key: &str,
    ) -> Result<u64, VaultError> {
        let generation = self.lock_generation.load(std::sync::atomic::Ordering::SeqCst);

        // The token is spent once and the endpoint rotates it; the response's
        // next refresh token is what this session keeps for its own refreshes.
        // **A refused release is a retypeable door, not a dead end**: a spent
        // enrolment token is what a password retry fixes, so its refusal gets
        // its own class instead of the raw OAuth error.
        let mut token: TokenResponse =
            self.client.refresh(refresh_token).await.map_err(|error| match error {
                VaultError::Api { status: 400, .. } | VaultError::Unauthorized => {
                    VaultError::ReleaseRefused
                }
                other => other,
            })?;
        let sync = self.client.sync(&token.access_token).await?;
        let unlocked = crypto::unlock_with_user_key(&token, user_key, &sync.profile)
            .map_err(VaultError::Crypto)?;
        if !unlocked.failed_orgs.is_empty() {
            tracing::warn!(
                event_name = "vault_org_keys_unavailable",
                orgs = ?unlocked.failed_orgs,
                "organization keys were not unlocked; their items are refused until the next unlock"
            );
        }

        let mut state = self.state.write();
        if self.lock_generation.load(std::sync::atomic::Ordering::SeqCst) != generation {
            return Err(VaultError::Locked);
        }
        // **News only when the token moved**: a redemption that answers the
        // released token again leaves the client's blob correct, so there is
        // nothing to rewrite. The transient copy is zeroized when it drops.
        let rotated = token
            .refresh_token
            .as_ref()
            .filter(|next| next.as_str() != refresh_token)
            .map(|next| Zeroizing::new(next.clone()));
        state.tokens = Some(Tokens {
            access: std::mem::take(&mut token.access_token),
            // **The endpoint may answer no new refresh token**, which is
            // valid OAuth2 and what `refresh()` already tolerates: the spent
            // token is still the session's then, and dropping it would force
            // the master password at the next 401.
            refresh: token.refresh_token.take().or_else(|| Some(refresh_token.to_owned())),
        });
        state.keys = Some(std::sync::Arc::new(unlocked));
        drop(state);
        self.touch();
        let _ = self.emit.emit(VaultUpdate::LockChanged { locked: false });
        if let Some(refresh_token) = rotated {
            self.announce_rotation(refresh_token.as_str());
        }
        Ok(generation)
    }

    /// The current access token, or `Locked` when there is none. The clone is
    /// zeroized when the caller drops it.
    fn access_token(&self) -> Result<Zeroizing<String>, VaultError> {
        self.lock_if_idle();
        let token = self
            .state
            .read()
            .tokens
            .as_ref()
            .map(|tokens| Zeroizing::new(tokens.access.clone()))
            .ok_or(VaultError::Locked)?;
        self.touch();
        Ok(token)
    }

    /// Refresh the access token. A missing or rejected refresh token clears
    /// the keys and tokens, which is what makes the next held call ask for
    /// the master password; a session with no refresh token must lock too,
    /// or the card would never ask and every call would repeat the 401.
    ///
    /// `spent` is the token that got the 401. Another call may have refreshed
    /// while this one waited on the gate; its token is then current and the
    /// refresh token was already spent, so that answer is handed back instead
    /// of redeeming the same refresh token twice.
    pub(crate) async fn refresh(&self, spent: &str) -> Result<Zeroizing<String>, VaultError> {
        let _gate = self.refresh_gate.lock().await;
        let current =
            self.state.read().tokens.as_ref().map(|tokens| Zeroizing::new(tokens.access.clone()));
        match current {
            None => return Err(VaultError::Locked),
            Some(access) if access.as_str() != spent => return Ok(access),
            Some(access) => drop(access),
        }
        let Some(mut refresh) = ({
            let state = self.state.read();
            state.tokens.as_ref().and_then(|tokens| tokens.refresh.clone()).map(Zeroizing::new)
        }) else {
            self.lock_with("failure");
            return Err(VaultError::Locked);
        };
        match self.client.refresh(refresh.as_str()).await {
            Ok(mut token) => {
                let access = Zeroizing::new(token.access_token.clone());
                // **Every transient copy is zeroized**: the previous token and
                // the announced rotation live only on this stack.
                let previous = refresh.clone();
                let next_refresh =
                    token.refresh_token.take().or_else(|| Some(std::mem::take(&mut refresh)));
                refresh.zeroize();
                // **A rotation is news only when the token moved.** An
                // endpoint that answers the same refresh token again would
                // otherwise make every client rewrite a blob nothing changed.
                let rotated = next_refresh
                    .as_ref()
                    .filter(|next| next.as_str() != previous.as_str())
                    .map(|next| Zeroizing::new(next.clone()));
                if let Some(tokens) = self.state.write().tokens.as_mut() {
                    tokens.access.zeroize();
                    if let Some(mut old) = tokens.refresh.take() {
                        old.zeroize();
                    }
                    tokens.access = std::mem::take(&mut token.access_token);
                    tokens.refresh = next_refresh;
                }
                if let Some(refresh_token) = rotated {
                    self.announce_rotation(refresh_token.as_str());
                }
                Ok(access)
            }
            Err(error) => {
                refresh.zeroize();
                self.lock_with("failure");
                Err(error)
            }
        }
    }

    /// Drop the tokens and the derived keys. The key types zeroize on drop.
    /// A lock that found a session open announces it, so every view's vault
    /// card redraws. The audit records the door that closed it.
    pub fn lock(&self) {
        self.lock_with("manual");
    }

    /// [`Self::lock`] with the door named: the rotation watcher's dispatch,
    /// the idle bound, or a failure.
    fn lock_with(&self, reason: &str) {
        // **Bumped before the state write**: an unlock that already read the
        // generation will find it changed and refuse to install its keys, so
        // this lock cannot be undone by network work that was already out.
        self.lock_generation.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let was_unlocked = {
            let mut state = self.state.write();
            let was_unlocked = state.keys.is_some();
            state.tokens = None;
            state.keys = None;
            was_unlocked
        };
        *self.last_used.lock() = None;
        // **A plaintext written for an approved read does not survive the
        // session it was approved under, nor does any read approval.**
        self.reveal.clear();
        self.approval_cache.clear_all();
        // **A lock is recorded when it locked something**: a second lock on
        // an already-locked session changed nothing.
        if was_unlocked {
            self.audit_event("lock", serde_json::json!({ "reason": reason }));
            let _ = self.emit.emit(VaultUpdate::LockChanged { locked: true });
        }
    }

    /// A decryption failure under a key that has not changed means the account
    /// rotated its keys: drop them, so the next held call asks for the master
    /// password rather than repeating a failure against stale keys.
    pub(crate) fn note_decrypt_failure(&self, caller: &SessionSlot, item: Option<&str>) {
        tracing::warn!(
            event_name = "vault_decrypt_failed",
            caller = %caller.display(),
            item = item,
            vault = %self.client.base(),
            "a vault decryption failed; the session's keys are dropped and the next call will unlock"
        );
        self.lock_with("failure");
    }

    /// A write must not run against keys the account rotated while the session
    /// stayed open: its ciphertext would be unreadable after the next unlock.
    /// The wrapped user key's fingerprint from unlock is compared with the
    /// one a fresh sync carries. The sync comes back so a write can stamp the
    /// account id from the same read that verified the key.
    pub(crate) async fn ensure_keys_current(
        &self,
        caller: &SessionSlot,
        item: Option<&str>,
    ) -> Result<SyncData, VaultError> {
        let keys = self.keys()?;
        let sync = self.sync().await?;
        let Some(profile_key) = sync.profile.key.as_deref().filter(|key| !key.is_empty()) else {
            // A sync that omits the key cannot prove the unlock still holds;
            // proceeding would be the corruption this check exists to stop.
            self.note_key_unverifiable(caller, item);
            return Err(VaultError::KeyUnverifiable);
        };
        if crypto::sha256_hex(profile_key.as_bytes()) != keys.user_key_fingerprint {
            self.note_key_rotation(caller, item);
            return Err(VaultError::KeyRotated);
        }
        Ok(sync)
    }

    /// Drop the keys when a sync cannot prove which user key the account
    /// holds, so the next call asks for the master password instead of
    /// writing under an unverified unlock.
    pub(crate) fn note_key_unverifiable(&self, caller: &SessionSlot, item: Option<&str>) {
        tracing::warn!(
            event_name = "vault_key_unverifiable",
            caller = %caller.display(),
            item = item,
            vault = %self.client.base(),
            "the sync carried no wrapped user key; the session is locked"
        );
        self.lock_with("failure");
    }

    /// Drop the keys after an account rotation; re-entering the master
    /// password is the only thing that fixes it.
    pub(crate) fn note_key_rotation(&self, caller: &SessionSlot, item: Option<&str>) {
        tracing::warn!(
            event_name = "vault_keys_rotated",
            caller = %caller.display(),
            item = item,
            vault = %self.client.base(),
            "the account's wrapped user key changed while unlocked; the session is locked"
        );
        self.lock_with("failure");
    }

    /// `GET /api/sync`, through the refresh path.
    pub(crate) async fn sync(&self) -> Result<SyncData, VaultError> {
        let token = self.access_token()?;
        match self.client.sync(&token).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.sync(&token).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn get_cipher(&self, id: &str) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.get_cipher(&token, id).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.get_cipher(&token, id).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn create_cipher(&self, body: &Value) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.create_cipher(&token, body).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.create_cipher(&token, body).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn update_cipher(&self, id: &str, body: &Value) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.update_cipher(&token, id, body).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.update_cipher(&token, id, body).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn trash_cipher(&self, id: &str) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.trash_cipher(&token, id).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.trash_cipher(&token, id).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn restore_cipher(&self, id: &str) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.restore_cipher(&token, id).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.restore_cipher(&token, id).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn list_folders(&self) -> Result<Vec<crate::vault::Folder>, VaultError> {
        let token = self.access_token()?;
        match self.client.list_folders(&token).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.list_folders(&token).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn create_folder(&self, name: &str) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.create_folder(&token, name).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.create_folder(&token, name).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn update_folder(&self, id: &str, name: &str) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.update_folder(&token, id, name).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.update_folder(&token, id, name).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn delete_folder(&self, id: &str) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.delete_folder(&token, id).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.delete_folder(&token, id).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn create_attachment_slot(
        &self,
        cipher_id: &str,
        body: &Value,
    ) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.create_attachment_slot(&token, cipher_id, body).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.create_attachment_slot(&token, cipher_id, body).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn upload_attachment(
        &self,
        cipher_id: &str,
        attachment_id: &str,
        data: &[u8],
    ) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.upload_attachment(&token, cipher_id, attachment_id, data).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.upload_attachment(&token, cipher_id, attachment_id, data).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn get_attachment_meta(
        &self,
        cipher_id: &str,
        attachment_id: &str,
    ) -> Result<crate::vault::AttachmentMeta, VaultError> {
        let token = self.access_token()?;
        match self.client.get_attachment_meta(&token, cipher_id, attachment_id).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.get_attachment_meta(&token, cipher_id, attachment_id).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    /// One attachment's body as the chunks the server sends: a 401 refreshes
    /// and retries before the body starts.
    pub(crate) async fn download_attachment_stream(
        &self,
        url: &str,
        max_bytes: u64,
    ) -> Result<impl futures::Stream<Item = Result<Vec<u8>, VaultError>> + Send + use<>, VaultError>
    {
        let token = self.access_token()?;
        match self.client.download_attachment_stream(&token, url, max_bytes).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.download_attachment_stream(&token, url, max_bytes).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    pub(crate) async fn delete_attachment(
        &self,
        cipher_id: &str,
        attachment_id: &str,
    ) -> Result<Value, VaultError> {
        let token = self.access_token()?;
        match self.client.delete_attachment(&token, cipher_id, attachment_id).await {
            Err(VaultError::Unauthorized) => {
                let token = self.refresh(&token).await?;
                match self.client.delete_attachment(&token, cipher_id, attachment_id).await {
                    Err(VaultError::Unauthorized) => {
                        self.lock_with("failure");
                        Err(VaultError::Locked)
                    }
                    other => other,
                }
            }
            other => other,
        }
    }

    /// One audit line: who, which tool, which item and field, what was
    /// decided, and what the operation did. Never a secret value. A search
    /// line adds `query`; every other tool keeps the eight base keys.
    pub(crate) fn audit(
        &self,
        caller: &SessionSlot,
        tool: VaultTool,
        item_id: Option<&str>,
        item_name: Option<&str>,
        field: Option<&str>,
        decision: &str,
        result: &str,
        query: Option<&str>,
    ) {
        let Some(audit) = &self.audit else { return };
        let mut line = serde_json::json!({
            "at": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true),
            "caller": caller.display().clone(),
            "tool": tool.as_str(),
            "item_id": item_id,
            "item_name": item_name,
            "field": field,
            "decision": decision,
            "result": result,
        });
        if let Some(query) = query {
            line["query"] = serde_json::json!(query);
        }
        if let Err(error) = audit.append(&line.to_string()) {
            // **The line names what a reader needs to place it**: whose call,
            // which item, and the file the append went to.
            tracing::error!(
                target: "forge_tools::vault",
                event_name = "vault_audit_write_failed",
                seat = %caller.display(),
                item = ?item_id,
                path = %audit.path.display(),
                %error,
                "a vault audit line was not written",
            );
        }
    }

    /// One lifecycle line: the event and its facts, never a value. Unlock,
    /// lock, the enrolment material's release and a token rotation each get
    /// one, so the audit says when the vault opened and closed without ever
    /// saying what it held.
    fn audit_event(&self, event: &str, detail: Value) {
        let Some(audit) = &self.audit else { return };
        let mut line = serde_json::Map::new();
        line.insert(
            "at".to_owned(),
            serde_json::json!(
                chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
            ),
        );
        line.insert("event".to_owned(), serde_json::json!(event));
        if let Value::Object(detail) = detail {
            for (key, value) in detail {
                line.insert(key, value);
            }
        }
        if let Err(error) = audit.append(&Value::Object(line).to_string()) {
            // A lifecycle line has no seat or item; its own event and the
            // audit file are what place it.
            tracing::error!(
                target: "forge_tools::vault",
                event_name = "vault_audit_write_failed",
                vault_event = %event,
                path = %audit.path.display(),
                %error,
                "a vault audit line was not written",
            );
        }
    }

    /// Seed item and optional field approvals for a seat, for cross-crate
    /// tests that cannot name the cache's private key types.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_seed_item_approval(
        &self,
        seat: &SessionSlot,
        item_id: &str,
        field: Option<&str>,
        revision_date: &str,
    ) {
        let generation = self.approval_generation();
        let fact = ValidationFact::Item(ItemRevision {
            revision_date: Some(revision_date.to_owned()),
            deleted: false,
        });
        let mut keys = vec![CacheKey::Metadata { seat: seat.clone(), item_id: item_id.to_owned() }];
        if let Some(field) = field {
            keys.push(CacheKey::Field {
                seat: seat.clone(),
                item_id: item_id.to_owned(),
                field: field.to_owned(),
            });
        }
        for key in keys {
            self.approval_cache.remember_now(key, fact.clone(), generation);
        }
    }

    /// Whether the seat holds an item-level approval for `item_id`, and for
    /// `field` when one is named.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_has_item_approval(
        &self,
        seat: &SessionSlot,
        item_id: &str,
        field: Option<&str>,
    ) -> bool {
        let key = match field {
            Some(field) => CacheKey::Field {
                seat: seat.clone(),
                item_id: item_id.to_owned(),
                field: field.to_owned(),
            },
            None => CacheKey::Metadata { seat: seat.clone(), item_id: item_id.to_owned() },
        };
        self.approval_cache.contains_key_for_test(&key)
    }

    /// Whether any cached approval exists for `seat`.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_has_seat_approvals(&self, seat: &SessionSlot) -> bool {
        self.approval_cache.any_for_seat_for_test(seat)
    }

    /// The cache's entries, keys, facts and generations only, formatted for
    /// a test that checks no item content was stored.
    #[cfg(any(test, feature = "testing"))]
    pub fn test_cache_dump(&self) -> String {
        format!("{:?}", self.approval_cache.snapshot_for_test())
    }
}

/// Compare two secret byte strings without an early exit on a differing
/// byte: unequal lengths answer false, and equal lengths fold every XOR
/// with OR so the cost does not depend on which byte differed.
fn constant_time_eq(left: &[u8], right: &[u8]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    left.iter().zip(right).fold(0u8, |accumulated, (a, b)| accumulated | (a ^ b)) == 0
}

/// The failure's class, for an audit line: never its message, which can
/// carry a server body or a signed URL.
pub(crate) fn reason_class(error: &VaultError) -> &'static str {
    match error {
        VaultError::Http(error) if error.is_timeout() => "timeout",
        VaultError::UnreadableReply(error) if error.is_timeout() => "timeout",
        VaultError::Http(_) => "http",
        VaultError::MissingKey(_) => "missing_key",
        VaultError::MissingPrivateKey => "missing_private_key",
        VaultError::KeyRotated => "key_rotated",
        VaultError::KeyUnverifiable => "key_unverifiable",
        VaultError::InvalidInput(_) => "invalid_input",
        VaultError::InvalidUrl(_) => "invalid_url",
        VaultError::AttachmentTooLarge { .. } => "attachment_too_large",
        VaultError::Locked => "locked",
        VaultError::LoginRefused => "login_refused",
        VaultError::ReleaseRefused => "release_refused",
        VaultError::Unauthorized => "unauthorized",
        VaultError::Forbidden(_) => "forbidden",
        VaultError::NotFound(_) => "not_found",
        VaultError::RateLimited { .. } => "rate_limited",
        VaultError::Api { .. } => "api",
        VaultError::Crypto(_) => "crypto",
        VaultError::InvalidResponse(_) => "invalid_response",
        VaultError::UnreadableReply(_) => "unreadable_reply",
    }
}

/// The shared vault session's state: whether it is locked and the idle bound
/// the config set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VaultState {
    pub locked: bool,
    pub idle_minutes: Option<u64>,
}

/// Install an unlocked state on a test session without the login round-trip.
#[cfg(any(test, feature = "testing"))]
pub fn test_install_unlocked(session: &VaultSession, unlocked: Unlocked) {
    let mut state = session.state.write();
    state.tokens =
        Some(Tokens { access: "test-access".to_owned(), refresh: Some("test-refresh".to_owned()) });
    state.keys = Some(std::sync::Arc::new(unlocked));
}

/// Whether the derived keys are present, WITHOUT running the idle check.
/// [`VaultSession::is_locked`] cannot answer this for a test: it runs the
/// very check the test is trying not to touch.
#[cfg(any(test, feature = "testing"))]
pub fn test_keys_present(session: &VaultSession) -> bool {
    session.state.read().keys.is_some()
}

/// Age the idle clock, so a test can put the session past its bound.
#[cfg(any(test, feature = "testing"))]
pub fn test_set_last_used(session: &VaultSession, at: std::time::SystemTime) {
    *session.last_used.lock() = Some(at);
}

/// A session over the connector's own client, for local test servers. The
/// production path builds the clients through the host's own trust setup.
#[cfg(any(test, feature = "testing"))]
pub fn test_session(
    config: &VaultConfig,
    app_support: Option<&Path>,
    store_key: &str,
) -> Result<VaultSession, VaultError> {
    test_session_with_emit(config, app_support, store_key, std::sync::Arc::new(TestEmit::default()))
}

/// [`test_session`] over an emit sink the test holds, so it can read what
/// the session announces.
#[cfg(any(test, feature = "testing"))]
pub fn test_session_with_emit(
    config: &VaultConfig,
    app_support: Option<&Path>,
    store_key: &str,
    emit: std::sync::Arc<dyn VaultEmit>,
) -> Result<VaultSession, VaultError> {
    let client = VaultClient::new(&config.url)?;
    VaultSession::with_client(config, app_support, store_key, client, emit)
}

/// What a session announced, for a test that holds the emit sink.
#[cfg(any(test, feature = "testing"))]
#[derive(Default)]
pub struct TestEmit {
    sent: parking_lot::Mutex<Vec<VaultUpdate>>,
    refuse: bool,
}

#[cfg(any(test, feature = "testing"))]
impl TestEmit {
    /// An emit that reports no answering subscriber would take the update,
    /// so a test can tell what the report says from what was delivered.
    pub fn refusing() -> Self {
        Self { sent: parking_lot::Mutex::new(Vec::new()), refuse: true }
    }

    /// Take everything emitted since the last take.
    pub fn take(&self) -> Vec<VaultUpdate> {
        std::mem::take(&mut *self.sent.lock())
    }
}

#[cfg(any(test, feature = "testing"))]
impl VaultEmit for TestEmit {
    fn emit(&self, update: VaultUpdate) -> bool {
        self.sent.lock().push(update);
        !self.refuse
    }
}

/// The append-only audit file, rotated 10 MB x 6.
struct VaultAudit {
    path: PathBuf,
    file: parking_lot::Mutex<AuditFile>,
}

struct AuditFile {
    file: std::fs::File,
    size: u64,
}

const AUDIT_MAX_BYTES: u64 = 10 * 1024 * 1024;
const AUDIT_MAX_FILES: usize = 6;

impl VaultAudit {
    fn new(app_support: &Path, store_key: &str) -> std::io::Result<Self> {
        use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
        let dir = app_support.join("vault");
        std::fs::create_dir_all(&dir)?;
        let path = dir.join(format!("audit-{store_key}.jsonl"));
        // `O_NOFOLLOW` refuses a planted symlink, and the explicit
        // set_permissions fixes an existing looser file's mode, which `mode`
        // only applies at creation.
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
        let size = file.metadata()?.len();
        Ok(Self { path, file: parking_lot::Mutex::new(AuditFile { file, size }) })
    }

    fn append(&self, line: &str) -> std::io::Result<()> {
        use std::io::Write;
        let mut audit = self.file.lock();
        let bytes = line.len() as u64 + 1;
        if audit.size + bytes > AUDIT_MAX_BYTES {
            rotate(&self.path, &mut audit)?;
        }
        audit.file.write_all(line.as_bytes())?;
        audit.file.write_all(b"\n")?;
        audit.size += bytes;
        audit.file.flush()
    }
}

fn rotate(path: &Path, audit: &mut AuditFile) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    match std::fs::remove_file(rotated_path(path, AUDIT_MAX_FILES)) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    for index in (1..AUDIT_MAX_FILES).rev() {
        let from = rotated_path(path, index);
        if from.exists() {
            std::fs::rename(&from, rotated_path(path, index + 1))?;
        }
    }
    // A failed rename is returned rather than followed by a truncate of the
    // file that was meant to move, which would destroy the audit.
    std::fs::rename(path, rotated_path(path, 1))?;
    let file = std::fs::OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)?;
    file.set_permissions(std::fs::Permissions::from_mode(0o600))?;
    audit.file = file;
    audit.size = 0;
    Ok(())
}

fn rotated_path(path: &Path, index: usize) -> PathBuf {
    PathBuf::from(format!("{}.{index}", path.display()))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> VaultConfig {
        VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        }
    }

    /// A wall-clock instant the given seconds in the past.
    fn seconds_ago(seconds: u64) -> std::time::SystemTime {
        std::time::SystemTime::now()
            .checked_sub(std::time::Duration::from_secs(seconds))
            .expect("the clock is older than the test's span")
    }

    /// Wait until a caller is parked on the session's unlock gate, bounded so
    /// a missed wake fails clearly rather than hanging.
    async fn wait_for_unlock_waiter(session: &VaultSession) {
        for _ in 0..10_000 {
            if session.test_unlock_waiters() >= 1 {
                return;
            }
            tokio::task::yield_now().await;
        }
        panic!("the queued caller never reached the unlock gate");
    }

    /// **A queued caller dropped before it acquires the gate is not counted
    /// as a waiter.** The test-only counter guards the queue-observing tests;
    /// a cancelled future must not leave it above zero.
    #[tokio::test]
    async fn a_dropped_unlock_waiter_leaves_no_count_behind() {
        let session = test_session(&config(), None, "test").expect("a session");
        let _held = session.unlock_gate.lock().await;
        let mut queued = Box::pin(session.unlock_with_password("open sesame".to_owned(), None));
        let mut context = std::task::Context::from_waker(std::task::Waker::noop());
        assert!(
            queued.as_mut().poll(&mut context).is_pending(),
            "precondition: the queued caller parks on the unlock gate",
        );
        assert_eq!(session.test_unlock_waiters(), 1, "precondition: the caller is counted");
        drop(queued);
        assert_eq!(session.test_unlock_waiters(), 0, "a dropped waiter is not leaked");
    }

    /// A released-material unlock announces only a moved token, so the client
    /// rewrites its blob with the lineage the redemption returned; a
    /// redemption that answers the released token again is not a rotation.
    #[tokio::test]
    async fn a_released_unlock_announces_only_a_moved_token() {
        for (next, announced) in [("next", true), ("released", false)] {
            assert_eq!(
                released_rotation_announcement(next).await,
                announced,
                "released unlock answering {next:?}",
            );
        }
    }

    /// Whether a released-material unlock whose redemption answers `next`
    /// produced a rotation announcement.
    async fn released_rotation_announcement(next: &str) -> bool {
        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key = crypto::derive_master_key("open sesame", "vault@example.com", &pre)
            .expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": next,
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let (address, _server) = serve(vec![
            response("200 OK", &token),
            response("200 OK", r#"{"profile":{},"folders":[],"ciphers":[]}"#),
        ])
        .await;
        let emit = std::sync::Arc::new(TestEmit::default());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session =
            test_session_with_emit(&config, None, "test", emit.clone()).expect("a session");

        session
            .unlock_released("released", &user_key.0.to_base64().to_string())
            .await
            .expect("the unlock");

        emit.take().iter().any(|update| matches!(update, VaultUpdate::Rotated { .. }))
    }

    /// **A redemption that answers no new refresh token keeps the one it
    /// spent.** OAuth2 allows the endpoint to omit it, and the refresh path
    /// already falls back to the spent token; dropping it here would leave
    /// the session with none and force the master password at the next 401.
    #[tokio::test]
    async fn a_released_unlock_without_a_new_refresh_token_keeps_the_one_it_spent() {
        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key = crypto::derive_master_key("open sesame", "vault@example.com", &pre)
            .expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let token = serde_json::json!({
            "access_token": "access",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let (address, _server) = serve(vec![
            response("200 OK", &token),
            response("200 OK", r#"{"profile":{},"folders":[],"ciphers":[]}"#),
        ])
        .await;
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, None, "test").expect("a session");

        session
            .unlock_released("released", &user_key.0.to_base64().to_string())
            .await
            .expect("the unlock");

        assert_eq!(
            session.current_refresh_token().as_ref().map(|token| token.as_str()),
            Some("released"),
            "the spent refresh token stays the session's when the endpoint answers none",
        );
    }

    /// **A refresh that answers the same token is not a rotation**, and one
    /// that answers a new token is announced, its value what the client
    /// rewrites with.
    #[tokio::test]
    async fn a_refresh_announces_only_a_changed_token() {
        for (next, announced) in [("same", false), ("next", true)] {
            assert_eq!(rotation_announcement(next).await, announced, "refresh answering {next:?}");
        }
    }

    /// Whether a refresh answering `next` produced a rotation announcement.
    async fn rotation_announcement(next: &str) -> bool {
        let body =
            serde_json::json!({ "access_token": "fresh", "refresh_token": next }).to_string();
        let (address, _server) = serve(vec![response("200 OK", &body)]).await;
        let emit = std::sync::Arc::new(TestEmit::default());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session =
            test_session_with_emit(&config, None, "test", emit.clone()).expect("a session");
        session.state.write().tokens =
            Some(Tokens { access: "stale".to_owned(), refresh: Some("same".to_owned()) });

        session.refresh("stale").await.expect("the refresh");

        emit.take().iter().any(|update| matches!(update, VaultUpdate::Rotated { .. }))
    }

    /// **The enrolment hand-out is a read like any other.** A session past its
    /// bound answers no material and announces the lock, so a device cannot
    /// enrol against a session the idle clock has already closed.
    #[test]
    fn the_enrolment_material_is_not_handed_out_past_the_idle_bound() {
        let emit = std::sync::Arc::new(TestEmit::default());
        let bound = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: Some(30),
        };
        let session =
            test_session_with_emit(&bound, None, "test", emit.clone()).expect("a session");
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        session.state.write().tokens =
            Some(Tokens { access: "access".to_owned(), refresh: Some("refresh".to_owned()) });

        assert!(session.enrolment_material().is_some(), "a fresh session hands the material out");
        *session.last_used.lock() = Some(seconds_ago(31 * 60));

        assert!(
            session.enrolment_material().is_none(),
            "a session past its bound hands nothing out",
        );
        assert!(session.is_locked(), "and the hand-out locked it");
        let announced = emit.take();
        match announced.first().expect("the lock is announced") {
            VaultUpdate::LockChanged { locked } => assert!(locked),
            other => panic!("the hand-out announced something else: {other:?}"),
        }
    }

    /// **Reading the enrolment material does not extend the idle clock.** The
    /// hand-out answers inside the bound without restamping, so polling for
    /// material cannot keep a session open past the bound.
    #[test]
    fn the_enrolment_material_read_does_not_extend_the_idle_clock() {
        let bound = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: Some(30),
        };
        let session = test_session(&bound, None, "test").expect("a session");
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        let stale = seconds_ago(29 * 60);
        *session.last_used.lock() = Some(stale);

        assert!(session.enrolment_material().is_some(), "inside the bound it answers");
        assert_eq!(
            *session.last_used.lock(),
            Some(stale),
            "the hand-out left the idle clock where it was",
        );

        *session.last_used.lock() = Some(seconds_ago(31 * 60));
        assert!(
            session.enrolment_material().is_none(),
            "past the bound it answers nothing without reviving the clock",
        );
    }

    /// **A lock that lands while a released-material unlock is out wins**,
    /// exactly as it does for the password path.
    #[tokio::test]
    async fn a_lock_during_a_released_unlock_is_not_undone_by_it() {
        use tokio::io::AsyncWriteExt;

        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key = crypto::derive_master_key("open sesame", "vault@example.com", &pre)
            .expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sync_seen, sync_seen_rx) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut sync_seen = Some(sync_seen);
            let mut released = Some(released);
            for index in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let _ = read_request(&mut socket).await;
                if index == 0 {
                    let _ = socket.write_all(response("200 OK", &token).as_bytes()).await;
                } else {
                    if let Some(signal) = sync_seen.take() {
                        let _ = signal.send(());
                    }
                    if let Some(held) = released.take() {
                        let _ = held.await;
                    }
                    let body = r#"{"profile":{},"folders":[],"ciphers":[]}"#;
                    let _ = socket.write_all(response("200 OK", body).as_bytes()).await;
                }
            }
        });

        let session = std::sync::Arc::new(
            test_session(
                &VaultConfig {
                    url: format!("http://{address}"),
                    email: "vault@example.com".to_owned(),
                    idle_minutes: None,
                },
                None,
                "test",
            )
            .expect("a session"),
        );
        let held = std::sync::Arc::clone(&session);
        let released_key = user_key.0.to_base64().to_string();
        let unlocking =
            tokio::spawn(async move { held.unlock_released("refresh", &released_key).await });
        sync_seen_rx.await.expect("the sync request is out");

        session.lock();
        let _ = release.send(());
        let refused = unlocking.await.expect("the unlock finishes");

        assert!(matches!(refused, Err(VaultError::Locked)), "the lock wins: {refused:?}");
        assert!(session.is_locked(), "the session stays locked");
    }

    /// **A lock that lands while an unlock is out wins.** The generation bump
    /// is what stops network work from installing keys under a lock the
    /// person pressed (or the idle clock fired) while the request was away.
    #[tokio::test]
    async fn a_lock_during_an_unlock_is_not_undone_by_it() {
        use tokio::io::AsyncWriteExt;

        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key = crypto::derive_master_key("open sesame", "vault@example.com", &pre)
            .expect("the master key");
        let (_user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let (sync_seen, sync_seen_rx) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let answers = [prelogin, token];
            let mut sync_seen = Some(sync_seen);
            let mut released = Some(released);
            for index in 0..3 {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let _ = read_request(&mut socket).await;
                if index == 2 {
                    // The sync is the last answer the unlock needs: hold it
                    // until the test's lock has landed.
                    if let Some(signal) = sync_seen.take() {
                        let _ = signal.send(());
                    }
                    if let Some(held) = released.take() {
                        let _ = held.await;
                    }
                    let body = r#"{"profile":{},"folders":[],"ciphers":[]}"#;
                    let _ = socket.write_all(response("200 OK", body).as_bytes()).await;
                } else if let Some(answer) = answers.get(index) {
                    let _ = socket.write_all(response("200 OK", answer).as_bytes()).await;
                }
            }
        });

        let session = std::sync::Arc::new(
            test_session(
                &VaultConfig {
                    url: format!("http://{address}"),
                    email: "vault@example.com".to_owned(),
                    idle_minutes: None,
                },
                None,
                "test",
            )
            .expect("a session"),
        );
        let held = std::sync::Arc::clone(&session);
        let unlocking = tokio::spawn(async move { held.unlock("open sesame", None).await });
        sync_seen_rx.await.expect("the sync request is out");

        session.lock();
        let _ = release.send(());
        let refused = unlocking.await.expect("the unlock finishes");

        assert!(matches!(refused, Err(VaultError::Locked)), "the lock wins: {refused:?}");
        assert!(session.is_locked(), "the session stays locked");
    }

    /// **A wrong password queued behind a legitimate unlock is refused.** The
    /// direct door chooses its branch under the unlock gate: the second caller
    /// arrives while the first unlock is still out, waits on the gate, and once
    /// the session is open must still prove its own password at the identity
    /// server rather than reading the open state back as its own.
    #[tokio::test]
    async fn a_wrong_password_queued_behind_an_unlock_is_refused() {
        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key = crypto::derive_master_key("open sesame", "vault@example.com", &pre)
            .expect("the master key");
        let (_user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "refresh",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        let (address, seen, release) = serve_held(
            vec![
                response("200 OK", &prelogin),
                response("200 OK", &token),
                response("200 OK", &sync),
                // The queued caller's own verification, once the first unlock is done.
                response(
                    "200 OK",
                    &serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string(),
                ),
                response("400 Bad Request", r#"{"error":"invalid"}"#),
            ],
            2,
        )
        .await;

        let session = std::sync::Arc::new(
            test_session(
                &VaultConfig {
                    url: format!("http://{address}"),
                    email: "vault@example.com".to_owned(),
                    idle_minutes: None,
                },
                None,
                "test",
            )
            .expect("a session"),
        );
        assert!(session.is_locked(), "precondition: the session starts locked");

        let first_session = std::sync::Arc::clone(&session);
        let first = tokio::spawn(async move {
            first_session.unlock_with_password("open sesame".to_owned(), None).await
        });
        seen.await.expect("the first unlock reached its sync");

        let second_session = std::sync::Arc::clone(&session);
        let second = tokio::spawn(async move {
            second_session.unlock_with_password("wrong password".to_owned(), None).await
        });
        wait_for_unlock_waiter(session.as_ref()).await;
        release.send(()).expect("release the held sync answer");
        first.await.expect("the first unlock finishes").expect("the right password unlocks");
        let refused = second.await.expect("the second unlock finishes");
        assert!(
            matches!(refused, Err(VaultError::LoginRefused)),
            "the queued wrong password is refused by the identity server: {refused:?}",
        );
        assert!(!session.is_locked(), "the first unlock left the session open");
    }

    /// **Stale released material queued behind a legitimate unlock is
    /// refused.** The queued caller's released material is checked against
    /// the session the first unlock installed, so material from before is
    /// refused rather than inheriting the first caller's unlock.
    #[tokio::test]
    async fn stale_released_material_queued_behind_an_unlock_is_refused() {
        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key = crypto::derive_master_key("open sesame", "vault@example.com", &pre)
            .expect("the master key");
        let (_user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let stale_key = crypto::make_symmetric_key();
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "fresh-refresh",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let sync = r#"{"profile":{},"folders":[],"ciphers":[]}"#.to_owned();
        let (address, seen, release) = serve_held(
            vec![
                response("200 OK", &prelogin),
                response("200 OK", &token),
                response("200 OK", &sync),
            ],
            2,
        )
        .await;

        let session = std::sync::Arc::new(
            test_session(
                &VaultConfig {
                    url: format!("http://{address}"),
                    email: "vault@example.com".to_owned(),
                    idle_minutes: None,
                },
                None,
                "test",
            )
            .expect("a session"),
        );
        assert!(session.is_locked(), "precondition: the session starts locked");

        let first_session = std::sync::Arc::clone(&session);
        let first = tokio::spawn(async move {
            first_session.unlock_with_password("open sesame".to_owned(), None).await
        });
        seen.await.expect("the first unlock reached its sync");

        let second_session = std::sync::Arc::clone(&session);
        let second = tokio::spawn(async move {
            second_session
                .unlock_with_released(VaultReleased {
                    refresh_token: "stale-refresh".to_owned(),
                    user_key: stale_key.to_base64().to_string(),
                })
                .await
        });
        wait_for_unlock_waiter(session.as_ref()).await;
        release.send(()).expect("release the held sync answer");
        first.await.expect("the first unlock finishes").expect("the right password unlocks");
        let refused = second.await.expect("the queued released unlock finishes");
        assert!(
            matches!(refused, Err(VaultError::ReleaseRefused)),
            "the stale released proof is refused: {refused:?}",
        );
        assert!(!session.is_locked(), "the first unlock left the session open");
    }

    /// **A lock landing during a password verification wins.** The verification
    /// captures the session's generation before its network work and answers
    /// `Locked` when the generation moved, so a lock the person pressed (or the
    /// idle bound fired) is never answered as a proven unlock.
    #[tokio::test]
    async fn a_lock_during_a_password_verification_wins() {
        use tokio::io::AsyncWriteExt;

        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = r#"{"access_token":"other","refresh_token":"other"}"#.to_owned();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let (login_seen, login_seen_rx) = tokio::sync::oneshot::channel();
        let (release, released) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut login_seen = Some(login_seen);
            let mut released = Some(released);
            for index in 0..2 {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let _ = read_request(&mut socket).await;
                let body = if index == 0 {
                    prelogin.clone()
                } else {
                    if let Some(signal) = login_seen.take() {
                        let _ = signal.send(());
                    }
                    if let Some(held) = released.take() {
                        let _ = held.await;
                    }
                    token.clone()
                };
                let reply = response("200 OK", &body);
                let _ = socket.write_all(reply.as_bytes()).await;
            }
        });
        let session = std::sync::Arc::new(
            test_session(
                &VaultConfig {
                    url: format!("http://{address}"),
                    email: "vault@example.com".to_owned(),
                    idle_minutes: None,
                },
                None,
                "test",
            )
            .expect("a session"),
        );
        test_install_unlocked(&session, unlocked_keys());
        let held = std::sync::Arc::clone(&session);
        let verifying =
            tokio::spawn(
                async move { held.unlock_with_password("open sesame".to_owned(), None).await },
            );
        login_seen_rx.await.expect("the verification reached its login");
        session.lock();
        let _ = release.send(());
        let answer = verifying.await.expect("the verification finishes");
        assert!(matches!(answer, Err(VaultError::Locked)), "the lock wins: {answer:?}");
        assert!(session.is_locked(), "the session stays locked");
    }

    /// **A refused password leaves the session locked.** The direct unlock
    /// must not install keys on a login the account refused; the caller draws
    /// the error and the vault asks again.
    #[tokio::test]
    async fn a_refused_password_leaves_the_session_locked() {
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let (address, _server) = serve(vec![
            response("200 OK", &prelogin),
            response("400 Bad Request", r#"{"error":"invalid"}"#),
        ])
        .await;
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, None, "test").expect("a session");

        let refused = session.unlock_with_password("wrong password".to_owned(), None).await;

        assert!(refused.is_err(), "a refused password is an error");
        assert!(session.is_locked(), "and the session stays locked");
    }

    /// **An already-unlocked session verifies the password at the identity
    /// server.** A wrong password refuses with `LoginRefused` and leaves the
    /// session as it was; the right one answers `Ok` without touching the
    /// held tokens or keys.
    #[tokio::test]
    async fn an_unlocked_session_verifies_the_password_at_the_identity_server() {
        let prelogin = serde_json::json!({ "kdf": 0, "kdfIterations": 100_000 }).to_string();
        let token = r#"{"access_token":"other","refresh_token":"other"}"#.to_owned();
        let (address, _server) = serve(vec![
            response("200 OK", &prelogin),
            response("400 Bad Request", r#"{"error":"invalid"}"#),
            response("200 OK", &prelogin),
            response("200 OK", &token),
        ])
        .await;
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, None, "test").expect("a session");
        test_install_unlocked(&session, unlocked_keys());
        let held_key = session.state.read().keys.clone().expect("the held key");

        let refused = session.unlock_with_password("wrong password".to_owned(), None).await;
        assert!(matches!(refused, Err(VaultError::LoginRefused)), "{refused:?}");
        assert!(!session.is_locked(), "the refused verification did not lock the session");

        session
            .unlock_with_password("open sesame".to_owned(), None)
            .await
            .expect("the verified password");
        let state = session.state.read();
        let tokens = state.tokens.as_ref().expect("the tokens stay");
        assert_eq!(tokens.access, "test-access", "the held access token is untouched");
        assert_eq!(tokens.refresh.as_deref(), Some("test-refresh"), "and the refresh token");
        assert!(
            state.keys.as_ref().is_some_and(|keys| Arc::ptr_eq(keys, &held_key)),
            "the held keys are untouched",
        );
    }

    /// **An already-unlocked session accepts released material only when it
    /// matches the session's own held state.** The same refresh token and
    /// user key answer `Ok`; another token, another key or no held token
    /// answer `ReleaseRefused`, and the held state is never disturbed.
    #[tokio::test]
    async fn an_unlocked_session_matches_released_material_against_its_own_state() {
        let session = test_session(&config(), None, "test").expect("a session");
        let key = crypto::make_symmetric_key();
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        let user_key = key.to_base64().to_string();

        let matching =
            VaultReleased { refresh_token: "test-refresh".to_owned(), user_key: user_key.clone() };
        session.unlock_with_released(matching).await.expect("matching material proves the unlock");
        assert!(!session.is_locked(), "the session stays unlocked");

        let wrong_token = VaultReleased {
            refresh_token: "another-refresh".to_owned(),
            user_key: user_key.clone(),
        };
        let refused = session.unlock_with_released(wrong_token).await;
        assert!(matches!(refused, Err(VaultError::ReleaseRefused)), "{refused:?}");

        let wrong_key = VaultReleased {
            refresh_token: "test-refresh".to_owned(),
            user_key: "not-the-key".to_owned(),
        };
        let refused = session.unlock_with_released(wrong_key).await;
        assert!(matches!(refused, Err(VaultError::ReleaseRefused)), "{refused:?}");

        if let Some(tokens) = session.state.write().tokens.as_mut() {
            tokens.refresh = None;
        }
        let no_token = VaultReleased { refresh_token: "test-refresh".to_owned(), user_key };
        let refused = session.unlock_with_released(no_token).await;
        assert!(matches!(refused, Err(VaultError::ReleaseRefused)), "{refused:?}");
        assert!(!session.is_locked(), "a refused release leaves the session open");
    }

    /// An already-unlocked release is audited by its door and outcome, the
    /// same shape the redemption path keeps.
    #[tokio::test]
    async fn an_already_unlocked_release_is_audited_by_door_and_outcome() {
        let dir = tempfile::tempdir().expect("tempdir");
        let session = test_session(&config(), Some(dir.path()), "store").expect("a session");
        let key = crypto::make_symmetric_key();
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        let user_key = key.to_base64().to_string();

        session
            .unlock_with_released(VaultReleased {
                refresh_token: "test-refresh".to_owned(),
                user_key: user_key.clone(),
            })
            .await
            .expect("matching material proves the unlock");
        let _ = session
            .unlock_with_released(VaultReleased { refresh_token: "wrong".to_owned(), user_key })
            .await;

        let events = audit_events(&dir);
        let lines: Vec<&serde_json::Value> =
            events.iter().filter(|line| line["event"] == "unlock").collect();
        assert_eq!(lines.len(), 2, "{events:?}");
        assert_eq!(lines[0]["door"], "released");
        assert_eq!(lines[0]["outcome"], "ok");
        assert_eq!(lines[1]["door"], "released");
        assert_eq!(lines[1]["outcome"], "failed");
        assert_eq!(lines[1]["reason"], "release_refused");
    }

    /// A lock clears the reveal directory: a plaintext written for an
    /// approved read does not survive the session it was approved under.
    #[test]
    fn a_lock_removes_the_reveal_files() {
        let session = test_session(&config(), None, "test").expect("a session");
        let paths = session
            .reveal()
            .write(&[("password".to_owned(), b"secret".to_vec())])
            .expect("the reveal writes");
        let root = paths[0].parent().expect("a parent").to_path_buf();
        assert!(root.exists());

        session.lock();

        assert!(!root.exists(), "the lock removed the reveal directory");
    }

    /// A session's end removes its reveal directory with it.
    #[test]
    fn a_session_end_removes_the_reveal_files() {
        let root = {
            let session = test_session(&config(), None, "test").expect("a session");
            let paths = session
                .reveal()
                .write(&[("password".to_owned(), b"secret".to_vec())])
                .expect("the reveal writes");
            paths[0].parent().expect("a parent").to_path_buf()
        };

        assert!(!root.exists(), "dropping the session removed the reveal directory");
    }

    /// The audit lines one session wrote.
    fn audit_events(dir: &tempfile::TempDir) -> Vec<serde_json::Value> {
        std::fs::read_to_string(dir.path().join("vault").join("audit-store.jsonl"))
            .unwrap_or_default()
            .lines()
            .map(|line| serde_json::from_str(line).expect("audit json"))
            .collect()
    }

    /// **A refused unlock is audited by its door and the failure's class**,
    /// never by its message, which can carry a server body.
    #[tokio::test]
    async fn a_refused_unlock_is_audited_with_its_class() {
        let dir = tempfile::tempdir().expect("tempdir");
        let (address, _server) = serve(vec![
            response("200 OK", r#"{"kdf":0,"kdfIterations":100000}"#),
            response("401 Unauthorized", ""),
        ])
        .await;
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, Some(dir.path()), "store").expect("a session");

        session
            .unlock_with_password("wrong password".to_owned(), None)
            .await
            .expect_err("the login is refused");

        let events = audit_events(&dir);
        let line = events.iter().find(|line| line["event"] == "unlock").expect("an unlock line");
        assert_eq!(line["door"], "password");
        assert_eq!(line["outcome"], "failed");
        assert_eq!(line["reason"], "login_refused", "the class, never the message");
        assert!(!line.to_string().contains("wrong password"), "no password in the audit");
    }

    /// **A timed-out unlock is audited as a failed unlock**: its door and the
    /// timeout reason, never a secret.
    #[test]
    fn a_timed_out_unlock_is_audited_with_the_timeout_reason() {
        for door in ["password", "released"] {
            let dir = tempfile::tempdir().expect("tempdir");
            let session = test_session(&config(), Some(dir.path()), "store").expect("a session");
            session.record_unlock_timeout(door);
            let events = audit_events(&dir);
            let line =
                events.iter().find(|line| line["event"] == "unlock").expect("an unlock line");
            assert_eq!(line["door"], door);
            assert_eq!(line["outcome"], "failed");
            assert_eq!(line["reason"], "timeout");
        }
    }

    /// A released-material unlock is the same event under its own door, and
    /// a success records the outcome.
    #[tokio::test]
    async fn a_released_unlock_is_audited_as_ok() {
        let pre =
            Prelogin { kdf: 0, kdf_iterations: 100_000, kdf_memory: None, kdf_parallelism: None };
        let master_key = crypto::derive_master_key("open sesame", "vault@example.com", &pre)
            .expect("the master key");
        let (user_key, wrapped_user_key) = master_key.make_user_key().expect("the user key");
        let token = serde_json::json!({
            "access_token": "access",
            "refresh_token": "released",
            "Key": wrapped_user_key.to_string(),
        })
        .to_string();
        let (address, _server) = serve(vec![
            response("200 OK", &token),
            response("200 OK", r#"{"profile":{},"folders":[],"ciphers":[]}"#),
        ])
        .await;
        let dir = tempfile::tempdir().expect("tempdir");
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, Some(dir.path()), "store").expect("a session");

        session
            .unlock_released("released", &user_key.0.to_base64().to_string())
            .await
            .expect("the unlock");

        let events = audit_events(&dir);
        let line = events.iter().find(|line| line["event"] == "unlock").expect("an unlock line");
        assert_eq!(line["door"], "released");
        assert_eq!(line["outcome"], "ok");
        assert!(line.get("reason").is_none(), "a success names no reason");
    }

    /// A lock of an already-locked session records nothing: nothing locked.
    #[test]
    fn a_lock_of_a_locked_session_is_not_audited() {
        let dir = tempfile::tempdir().expect("tempdir");
        let session = test_session(&config(), Some(dir.path()), "store").expect("a session");

        session.lock();

        let events = audit_events(&dir);
        assert!(!events.iter().any(|line| line["event"] == "lock"), "{events:?}");
    }

    /// **A lock records the door that closed it**: the rotation watcher's
    /// dispatch or the idle bound.
    #[test]
    fn a_lock_is_audited_with_its_reason() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, Some(dir.path()), "store").expect("a session");
        test_install_unlocked(
            &session,
            crypto::Unlocked {
                user_key: crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        session.lock();

        let events = audit_events(&dir);
        let line = events.iter().find(|line| line["event"] == "lock").expect("a lock line");
        assert_eq!(line["reason"], "manual");

        let idle_dir = tempfile::tempdir().expect("tempdir");
        let idle_config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: Some(1),
        };
        let idle = test_session(&idle_config, Some(idle_dir.path()), "store").expect("a session");
        test_install_unlocked(
            &idle,
            crypto::Unlocked {
                user_key: crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        test_set_last_used(
            &idle,
            std::time::SystemTime::now() - std::time::Duration::from_secs(120),
        );
        assert!(idle.is_locked(), "the idle bound locked the session");

        let events = audit_events(&idle_dir);
        let line = events.iter().find(|line| line["event"] == "lock").expect("a lock line");
        assert_eq!(line["reason"], "idle");
    }

    /// The enrolment material's release is audited, and the line never
    /// carries the material it handed out.
    #[test]
    fn an_enrolment_release_is_audited_without_its_value() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, Some(dir.path()), "store").expect("a session");
        test_install_unlocked(
            &session,
            crypto::Unlocked {
                user_key: crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );

        let material = session.enrolment_material().expect("the material");
        assert_eq!(material.refresh_token, "test-refresh");

        let events = audit_events(&dir);
        let line = events
            .iter()
            .find(|line| line["event"] == "enrolment_material_released")
            .expect("a release line");
        let text = line.to_string();
        assert!(!text.contains("test-refresh"), "the token is never recorded: {text}");
        assert!(!text.contains(&material.user_key), "the user key is never recorded: {text}");
    }

    /// A token rotation is audited, and the line never carries the token.
    #[tokio::test]
    async fn a_rotation_is_audited_without_its_token() {
        let body = serde_json::json!({ "access_token": "fresh", "refresh_token": "next-token" })
            .to_string();
        let (address, _server) = serve(vec![response("200 OK", &body)]).await;
        let dir = tempfile::tempdir().expect("tempdir");
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, Some(dir.path()), "store").expect("a session");
        session.state.write().tokens =
            Some(Tokens { access: "stale".to_owned(), refresh: Some("same".to_owned()) });

        session.refresh("stale").await.expect("the refresh rotates the token");

        let events = audit_events(&dir);
        let line =
            events.iter().find(|line| line["event"] == "token_rotation").expect("a rotation line");
        assert!(!line.to_string().contains("next-token"), "the token is never recorded");
    }

    #[test]
    fn a_new_session_is_locked() {
        let session = test_session(&config(), None, "test").expect("a session");
        assert!(session.is_locked());
        assert!(matches!(session.keys(), Err(VaultError::Locked)));
    }

    async fn read_request(socket: &mut tokio::net::TcpStream) -> Vec<u8> {
        use tokio::io::AsyncReadExt;
        let mut buf = Vec::new();
        let mut chunk = [0u8; 8192];
        loop {
            let read = socket.read(&mut chunk).await.unwrap_or(0);
            if read == 0 {
                break;
            }
            buf.extend_from_slice(&chunk[..read]);
            if let Some(end) = buf.windows(4).position(|window| window == b"\r\n\r\n") {
                let headers = String::from_utf8_lossy(&buf[..end]).to_lowercase();
                let length: usize = headers
                    .lines()
                    .find_map(|line| line.strip_prefix("content-length:"))
                    .and_then(|value| value.trim().parse().ok())
                    .unwrap_or(0);
                if buf.len() >= end + 4 + length {
                    break;
                }
            }
        }
        buf
    }

    /// Serve `responses` in order, one request per response.
    async fn serve(responses: Vec<String>) -> (std::net::SocketAddr, tokio::task::JoinHandle<()>) {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let handle = tokio::spawn(async move {
            for response in responses {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let _ = read_request(&mut socket).await;
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (address, handle)
    }

    /// Serve `responses` in order, one request per response, holding the
    /// response at `hold_index` until `release` is sent and signalling `seen`
    /// when that request arrives.
    async fn serve_held(
        responses: Vec<String>,
        hold_index: usize,
    ) -> (std::net::SocketAddr, tokio::sync::oneshot::Receiver<()>, tokio::sync::oneshot::Sender<()>)
    {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let address = listener.local_addr().expect("addr");
        let (seen_tx, seen_rx) = tokio::sync::oneshot::channel();
        let (release_tx, release_rx) = tokio::sync::oneshot::channel();
        tokio::spawn(async move {
            let mut seen = Some(seen_tx);
            let mut release = Some(release_rx);
            for (index, response) in responses.into_iter().enumerate() {
                let (mut socket, _) = listener.accept().await.expect("accept");
                let _ = read_request(&mut socket).await;
                if index == hold_index {
                    if let Some(signal) = seen.take() {
                        let _ = signal.send(());
                    }
                    if let Some(held) = release.take() {
                        let _ = held.await;
                    }
                }
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });
        (address, seen_rx, release_tx)
    }

    fn response(status: &str, body: &str) -> String {
        // **One request per connection**: the server closes after answering,
        // so the client must be told not to reuse it.
        format!(
            "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
    }

    fn session_for(address: std::net::SocketAddr) -> VaultSession {
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, None, "test").expect("a session");
        session.state.write().tokens =
            Some(Tokens { access: "stale".to_owned(), refresh: Some("good".to_owned()) });
        session
    }

    /// The material a device enrols with is the session's current refresh
    /// token and the account's user key, and nothing when either is missing.
    #[test]
    fn the_enrolment_material_is_the_refresh_token_and_user_key() {
        let session = test_session(&config(), None, "test").expect("a session");
        assert!(session.enrolment_material().is_none(), "a locked session enrols nothing");

        let key = crypto::make_symmetric_key();
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: key.clone(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        let material = session.enrolment_material().expect("the unlocked material");
        assert_eq!(material.refresh_token, "test-refresh");
        assert_eq!(
            material.user_key,
            key.to_base64().to_string(),
            "the user key is the one the unlock holds",
        );

        if let Some(tokens) = session.state.write().tokens.as_mut() {
            tokens.refresh = None;
        }
        assert!(
            session.enrolment_material().is_none(),
            "a session with no refresh token enrols nothing: the blob could never refresh",
        );
    }

    /// The idle bound locks the session on its next read, announces it, and
    /// leaves an unconfigured session alone.
    #[test]
    fn the_idle_bound_locks_the_session_on_its_next_read() {
        /// A wall-clock instant `seconds` in the past.
        fn ago(seconds: u64) -> std::time::SystemTime {
            std::time::SystemTime::now()
                .checked_sub(std::time::Duration::from_secs(seconds))
                .expect("the wall clock is older than the test's span")
        }

        let emit = std::sync::Arc::new(TestEmit::default());
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: Some(30),
        };
        let session =
            test_session_with_emit(&config, None, "test", emit.clone()).expect("a session");
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );

        // A use inside the bound keeps it open and re-stamps the clock.
        *session.last_used.lock() = Some(ago(29 * 60));
        assert!(!session.is_locked(), "a read inside the bound leaves the session open");
        assert!(session.keys().is_ok());

        // Past the bound, the next read locks it.
        *session.last_used.lock() = Some(ago(31 * 60));
        assert!(session.is_locked(), "a read past the bound locks the session");
        assert!(session.keys().is_err());
        let announced = emit.take();
        match announced.first().expect("the idle lock is announced") {
            VaultUpdate::LockChanged { locked } => assert!(locked),
            other => panic!("the idle lock announced something else: {other:?}"),
        }

        // No bound means no idle lock, however old the stamp.
        let open = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&open, None, "test").expect("a session");
        test_install_unlocked(
            &session,
            Unlocked {
                user_key: crypto::make_symmetric_key(),
                private_key: None,
                org_keys: std::collections::HashMap::new(),
                failed_orgs: Vec::new(),
                user_key_fingerprint: String::new(),
            },
        );
        *session.last_used.lock() = Some(ago(365 * 24 * 60 * 60));
        assert!(!session.is_locked(), "an unconfigured session never locks itself");
    }

    /// A rotation is announced with the new token, and the frame's Debug never
    /// prints it.
    #[tokio::test]
    async fn a_rotation_announces_the_new_token_and_redacts_it() {
        let (address, server) = serve(vec![
            response("401 Unauthorized", ""),
            response("200 OK", r#"{"access_token":"fresh","refresh_token":"next"}"#),
            response("200 OK", r#"{"profile":{},"folders":[],"ciphers":[]}"#),
        ])
        .await;
        let emit = std::sync::Arc::new(TestEmit::default());
        let config = VaultConfig {
            url: format!("http://{address}"),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session =
            test_session_with_emit(&config, None, "test", emit.clone()).expect("a session");
        session.state.write().tokens =
            Some(Tokens { access: "stale".to_owned(), refresh: Some("good".to_owned()) });

        session.sync().await.expect("the refresh recovers the call");

        let announced = emit.take();
        let frame = announced.first().expect("the rotation is announced");
        match frame {
            VaultUpdate::Rotated { refresh_token } => assert_eq!(refresh_token.as_str(), "next"),
            other => panic!("the rotation announced something else: {other:?}"),
        }
        assert!(
            !format!("{frame:?}").contains("next"),
            "the rotated token is a secret and the Debug line redacts it",
        );
        server.await.expect("server");
    }

    /// A 401 tries the refresh token, and the retry uses the refreshed token.
    #[tokio::test]
    async fn a_401_refreshes_and_retries() {
        let (address, server) = serve(vec![
            response("401 Unauthorized", ""),
            response("200 OK", r#"{"access_token":"fresh","refresh_token":"next"}"#),
            response("200 OK", r#"{"profile":{},"folders":[],"ciphers":[]}"#),
        ])
        .await;
        let session = session_for(address);

        let sync = session.sync().await.expect("the refresh recovers the call");

        assert!(sync.ciphers.is_empty());
        {
            let state = session.state.read();
            let tokens = state.tokens.as_ref().expect("tokens survive");
            assert_eq!(tokens.access, "fresh");
            assert_eq!(tokens.refresh.as_deref(), Some("next"));
        }
        server.await.expect("server");
    }

    /// Two concurrent 401s redeem the rotating refresh token once: the second
    /// reads the access token the first stored instead of spending it again.
    /// The server answers exactly one request, so a second would fail.
    #[tokio::test]
    async fn concurrent_refreshes_spend_the_token_once() {
        let (address, server) =
            serve(vec![response("200 OK", r#"{"access_token":"fresh","refresh_token":"next"}"#)])
                .await;
        let session = session_for(address);

        let (first, second) = tokio::join!(session.refresh("stale"), session.refresh("stale"));

        assert_eq!(first.expect("the first refresh succeeds").as_str(), "fresh");
        assert_eq!(second.expect("the second reads the fresh token").as_str(), "fresh");
        {
            let state = session.state.read();
            let tokens = state.tokens.as_ref().expect("tokens survive");
            assert_eq!(tokens.access, "fresh");
            assert_eq!(tokens.refresh.as_deref(), Some("next"), "the rotated token is kept");
        }
        server.await.expect("the single response was taken");
    }

    /// A rejected refresh locks the session, so the next held call asks for
    /// the master password rather than repeating the 401.
    #[tokio::test]
    async fn a_rejected_refresh_locks_the_session() {
        let (address, server) = serve(vec![
            response("401 Unauthorized", ""),
            response("400 Bad Request", r#"{"error":"invalid_grant"}"#),
        ])
        .await;
        let session = session_for(address);

        let error = session.sync().await.expect_err("the refresh fails");

        assert!(session.is_locked(), "the failed refresh locks the session: {error}");
        assert!(session.state.read().tokens.is_none(), "the tokens are dropped");
        server.await.expect("server");
    }

    /// A session with tokens but no refresh token locks on the first 401
    /// rather than returning Locked while still reading unlocked.
    #[tokio::test]
    async fn a_session_without_a_refresh_token_locks_on_401() {
        let (address, server) = serve(vec![response("401 Unauthorized", "")]).await;
        let session = test_session(
            &VaultConfig {
                url: format!("http://{address}"),
                email: "vault@example.com".to_owned(),
                idle_minutes: None,
            },
            None,
            "test",
        )
        .expect("a session");
        session.state.write().tokens = Some(Tokens { access: "stale".to_owned(), refresh: None });

        let error = session.sync().await.expect_err("no refresh token");

        assert!(matches!(error, VaultError::Locked));
        assert!(session.is_locked(), "a missing refresh token locks the session");
        server.await.expect("server");
    }

    #[test]
    fn an_audit_line_carries_the_decision_and_no_value() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, Some(dir.path()), "store").expect("session");
        session.audit(
            &SessionSlot::orchestrator("Default", "forge"),
            VaultTool::Get,
            Some("item-id"),
            Some("bank"),
            Some("password"),
            "approve",
            "ok",
            None,
        );
        let path = dir.path().join("vault").join("audit-store.jsonl");
        let line = std::fs::read_to_string(path).expect("audit line");
        let value: serde_json::Value = serde_json::from_str(line.trim()).expect("audit json");
        let object = value.as_object().expect("an audit line is an object");
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["at", "caller", "decision", "field", "item_id", "item_name", "result", "tool"],
            "the line carries the decision's facts and no value field",
        );
        assert_eq!(value["decision"], "approve");
        assert_eq!(value["tool"], "vault__get");
        assert_eq!(value["field"], "password");
        assert_eq!(value["item_id"], "item-id");
    }

    /// A search audit line carries `query`; a non-search line omits the key
    /// entirely rather than writing null.
    #[test]
    fn a_search_audit_line_carries_the_query() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: None,
        };
        let session = test_session(&config, Some(dir.path()), "store").expect("session");
        let seat = SessionSlot::orchestrator("Default", "forge");
        session.audit(&seat, VaultTool::Search, None, None, None, "approve", "ok", Some("bank"));
        session.audit(
            &seat,
            VaultTool::Get,
            Some("item-id"),
            Some("bank"),
            Some("password"),
            "approve",
            "ok",
            None,
        );
        let path = dir.path().join("vault").join("audit-store.jsonl");
        let audit = std::fs::read_to_string(path).expect("audit lines");
        let lines: Vec<serde_json::Value> =
            audit.lines().map(|line| serde_json::from_str(line).expect("json")).collect();
        assert_eq!(lines.len(), 2);
        assert_eq!(lines[0]["tool"], "vault__search");
        assert_eq!(lines[0]["query"], "bank");
        assert_eq!(lines[1]["tool"], "vault__get");
        assert!(lines[1].get("query").is_none(), "a non-search line omits query: {}", lines[1]);
        let mut keys: Vec<&str> =
            lines[1].as_object().expect("object").keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            ["at", "caller", "decision", "field", "item_id", "item_name", "result", "tool"],
        );
    }

    /// An existing audit file with looser permissions is repaired on open,
    /// which `mode(0o600)` alone does not do.
    #[test]
    fn the_audit_file_is_private_even_when_it_existed_looser() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).expect("dir");
        let path = vault.join("audit-store.jsonl");
        std::fs::write(&path, "").expect("file");
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).expect("chmod");

        let _audit = VaultAudit::new(dir.path(), "store").expect("audit");

        assert_eq!(
            std::fs::metadata(&path).expect("metadata").permissions().mode() & 0o777,
            0o600,
            "the audit file is private",
        );
    }

    /// A symlink planted at the audit path is refused rather than followed, so
    /// a line cannot be appended through it.
    #[test]
    fn the_audit_refuses_a_symlink() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().expect("tempdir");
        let vault = dir.path().join("vault");
        std::fs::create_dir_all(&vault).expect("dir");
        let target = dir.path().join("target");
        std::fs::write(&target, "").expect("target");
        symlink(&target, vault.join("audit-store.jsonl")).expect("symlink");

        assert!(VaultAudit::new(dir.path(), "store").is_err(), "the symlink is not followed");
        assert_eq!(std::fs::read(&target).expect("target read"), b"");
    }

    /// A decryption failure under a known key means the account rotated them:
    /// the session drops them and the next held call asks for the password.
    #[test]
    fn a_decrypt_failure_drops_the_keys() {
        let session = test_session(&config(), None, "test").expect("a session");
        session.state.write().keys = Some(std::sync::Arc::new(Unlocked {
            user_key: crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        }));
        assert!(!session.is_locked());

        session.note_decrypt_failure(&SessionSlot::orchestrator("Default", "forge"), None);

        assert!(session.is_locked(), "the stale keys are dropped");
        assert!(matches!(session.keys(), Err(VaultError::Locked)));
    }

    #[test]
    fn the_audit_rotates_through_six_files() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().expect("tempdir");
        let audit = VaultAudit::new(dir.path(), "store").expect("audit");
        // 2 MiB lines: a 10 MiB file rotates within five writes, so 29 writes
        // drive seven rotations - enough to evict a `.6` once and prove the
        // cap holds at six rotated files.
        let line = "x".repeat(2 * 1024 * 1024);
        for _ in 0..29 {
            audit.append(&line).expect("append");
        }
        let base = dir.path().join("vault");
        for index in 1..=6 {
            assert!(
                base.join(format!("audit-store.jsonl.{index}")).exists(),
                "rotation {index} exists",
            );
        }
        assert!(
            !base.join("audit-store.jsonl.7").exists(),
            "the audit keeps at most six rotated files; .7 is never written",
        );
        for name in ["audit-store.jsonl", "audit-store.jsonl.1"] {
            assert_eq!(
                std::fs::metadata(base.join(name)).expect("metadata").permissions().mode() & 0o777,
                0o600,
                "{name} is private",
            );
        }
    }

    fn unlocked_keys() -> Unlocked {
        Unlocked {
            user_key: crypto::make_symmetric_key(),
            private_key: None,
            org_keys: std::collections::HashMap::new(),
            failed_orgs: Vec::new(),
            user_key_fingerprint: String::new(),
        }
    }

    fn unlocked_session() -> VaultSession {
        let session = test_session(&config(), None, "test").expect("a session");
        test_install_unlocked(&session, unlocked_keys());
        session
    }

    fn item_fact() -> ValidationFact {
        ValidationFact::Item(ItemRevision {
            revision_date: Some("rev-1".to_owned()),
            deleted: false,
        })
    }

    fn metadata_key(seat: &SessionSlot, item_id: &str) -> CacheKey {
        CacheKey::Metadata { seat: seat.clone(), item_id: item_id.to_owned() }
    }

    fn field_key(seat: &SessionSlot, item_id: &str, field: &str) -> CacheKey {
        CacheKey::Field { seat: seat.clone(), item_id: item_id.to_owned(), field: field.to_owned() }
    }

    fn fill_key(seat: &SessionSlot, item_id: &str) -> CacheKey {
        CacheKey::Fill {
            seat: seat.clone(),
            item_id: item_id.to_owned(),
            field: "password".to_owned(),
            origin: "https://bank.example".to_owned(),
        }
    }

    fn attachment_key(seat: &SessionSlot, item_id: &str) -> CacheKey {
        CacheKey::Attachment {
            seat: seat.clone(),
            item_id: item_id.to_owned(),
            attachment_id: "att-1".to_owned(),
            destination: "/tmp/out".to_owned(),
            resolved_path: "/tmp/out".to_owned(),
        }
    }

    fn search_key(seat: &SessionSlot, query: &str) -> CacheKey {
        CacheKey::Search { seat: seat.clone(), query: query.to_owned(), limit: 20, detail: false }
    }

    fn folder_list_key(seat: &SessionSlot) -> CacheKey {
        CacheKey::FolderList { seat: seat.clone() }
    }

    /// Any lock clears the whole approval cache: manual, idle and failure.
    #[tokio::test]
    async fn a_lock_clears_every_cached_approval() {
        let seat = SessionSlot::thread("Busytools", "forge", "worker");

        let manual = unlocked_session();
        manual.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
        assert!(manual.test_has_seat_approvals(&seat));
        manual.lock();
        assert!(!manual.test_has_seat_approvals(&seat), "the manual lock cleared the cache");

        let idle_config = VaultConfig {
            url: "http://127.0.0.1:1".to_owned(),
            email: "vault@example.com".to_owned(),
            idle_minutes: Some(1),
        };
        let idle = test_session(&idle_config, None, "test").expect("a session");
        test_install_unlocked(&idle, unlocked_keys());
        idle.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
        test_set_last_used(&idle, seconds_ago(120));
        assert!(idle.is_locked(), "the idle bound locked the session");
        assert!(!idle.test_has_seat_approvals(&seat), "the idle lock cleared the cache");

        let (address, server) = serve(vec![response("401 Unauthorized", "")]).await;
        let failure = test_session(
            &VaultConfig {
                url: format!("http://{address}"),
                email: "vault@example.com".to_owned(),
                idle_minutes: None,
            },
            None,
            "test",
        )
        .expect("a session");
        test_install_unlocked(&failure, unlocked_keys());
        failure.state.write().tokens = Some(Tokens { access: "stale".to_owned(), refresh: None });
        failure.test_seed_item_approval(&seat, "item-1", Some("password"), "rev-1");
        let refused = failure.sync().await;
        assert!(matches!(refused, Err(VaultError::Locked)), "the 401 locked the session");
        assert!(!failure.test_has_seat_approvals(&seat), "the failure lock cleared the cache");
        server.await.expect("server");
    }

    #[test]
    fn a_seat_clear_leaves_other_seats() {
        let session = unlocked_session();
        let first = SessionSlot::thread("Busytools", "forge", "first");
        let second = SessionSlot::thread("Busytools", "forge", "second");
        session.test_seed_item_approval(&first, "item-1", Some("password"), "rev-1");
        session.test_seed_item_approval(&second, "item-1", None, "rev-1");

        session.clear_seat_approvals(&first);

        assert!(!session.test_has_seat_approvals(&first), "the cleared seat holds nothing");
        assert!(session.test_has_seat_approvals(&second), "the other seat keeps its approvals");
    }

    #[test]
    fn invalidation_helpers_clear_the_expected_scopes() {
        let session = unlocked_session();
        let first = SessionSlot::thread("Busytools", "forge", "first");
        let second = SessionSlot::thread("Busytools", "forge", "second");
        let generation = session.approval_generation();
        let has = |key: &CacheKey| session.approvals().contains_key_for_test(key);
        let seed = |key: CacheKey, fact: ValidationFact| {
            session.approvals().remember(key, fact, generation);
        };
        let seed_all = || {
            session.test_seed_item_approval(&first, "item-1", Some("password"), "rev-1");
            session.test_seed_item_approval(&second, "item-1", Some("password"), "rev-1");
            session.test_seed_item_approval(&first, "item-2", Some("password"), "rev-2");
            seed(fill_key(&first, "item-1"), item_fact());
            seed(attachment_key(&second, "item-1"), item_fact());
            seed(search_key(&first, "bank"), ValidationFact::SyncFingerprint(7));
            seed(search_key(&second, "bank"), ValidationFact::SyncFingerprint(7));
            seed(folder_list_key(&first), ValidationFact::FolderFingerprint(9));
            seed(folder_list_key(&second), ValidationFact::FolderFingerprint(9));
        };

        seed_all();
        session.invalidate_item_write("item-1");

        assert!(!has(&metadata_key(&first, "item-1")));
        assert!(!has(&field_key(&first, "item-1", "password")));
        assert!(!has(&metadata_key(&second, "item-1")));
        assert!(!has(&field_key(&second, "item-1", "password")));
        assert!(!has(&fill_key(&first, "item-1")));
        assert!(!has(&attachment_key(&second, "item-1")));
        assert!(!has(&search_key(&first, "bank")), "an item write clears every search");
        assert!(!has(&search_key(&second, "bank")));
        assert!(has(&metadata_key(&first, "item-2")), "another item survives");
        assert!(has(&field_key(&first, "item-2", "password")));
        assert!(has(&folder_list_key(&first)), "folder lists survive an item write");
        assert!(has(&folder_list_key(&second)));

        seed(search_key(&first, "bank"), ValidationFact::SyncFingerprint(7));
        seed(search_key(&second, "bank"), ValidationFact::SyncFingerprint(7));
        session.invalidate_create_write();

        assert!(!has(&search_key(&first, "bank")), "a create clears every search");
        assert!(!has(&search_key(&second, "bank")));
        assert!(has(&metadata_key(&first, "item-2")), "item entries survive a create");
        assert!(has(&folder_list_key(&first)), "folder lists survive a create");

        seed(search_key(&first, "bank"), ValidationFact::SyncFingerprint(7));
        session.invalidate_folder_write();

        assert!(!has(&search_key(&first, "bank")), "a folder write clears searches");
        assert!(!has(&folder_list_key(&first)), "a folder write clears folder lists");
        assert!(!has(&folder_list_key(&second)));
        assert!(has(&metadata_key(&first, "item-2")), "item entries survive a folder write");
    }
}
