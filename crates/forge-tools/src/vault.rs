//! The vault family: the Vaultwarden connector, its process-wide session,
//! the thirteen single tools plus `vault__batch` (every uncached call held
//! for the reader's approval, with an identical repeat read by the same seat
//! while the vault stays unlocked reusing its approval, audited `cached`;
//! valid write calls always park a card, and a batch whose every action is already
//! cached runs with no card), and the parked calls a held operation raises.
//!
//! The module owns the wire shapes ([`models`]), the encryption primitives
//! ([`crypto`]), the HTTP client ([`client`]), the session's tokens and
//! unlocked account ([`session`]), the description and dispatch of every
//! tool ([`tools`]), what a held call is and what answering it means
//! ([`facade`]), and the registry those calls park in ([`ask`]).
//!
//! # The host seam
//!
//! The workspace holds the machine-wide session and the ask registry; this
//! crate owns their types and policy. What the family needs from its host
//! arrives through [`VaultHost`] (the live session, the caller's working
//! directory) and [`VaultEmit`] (the updates a parked call and a lock
//! change produce); what it reports back arrives through
//! [`forge_primitives::AskSink`] (the ask's number and its settlement),
//! and what a view reads arrives through [`forge_primitives::AskSource`]
//! (`VaultAsks` reports the calls it holds). Nothing here names a
//! workspace type.

pub mod ask;
pub mod cache;
pub mod client;
pub mod crypto;
pub mod facade;
pub mod models;
pub mod reveal;
pub mod session;
pub mod tools;

pub use ask::VaultAsks;
pub use client::{REQUEST_TIMEOUT, UNLOCK_BOUND, VaultClient};
pub use crypto::Unlocked;
pub(crate) use facade::MAX_BATCH_ACTIONS;
#[cfg(any(test, feature = "testing"))]
pub use facade::MockVaultFacade;
pub use facade::{
    BatchItemOutcome, ProdVaultFacade, VaultAction, VaultBatchOutcome, VaultFacade, VaultToolError,
};
pub use models::{
    AttachmentMeta, Folder, Organization, Prelogin, Profile, SyncData, TokenResponse, TwoFactorCode,
};
pub use session::{VaultConfig, VaultSession, VaultState};
pub use tools::VaultTools;

use std::path::PathBuf;

use forge_primitives::SessionSlot;
use forge_primitives::vault::{VaultAskEnding, VaultDraft};
use thiserror::Error;
use uuid::Uuid;

/// One update the vault family produces, in the family's own vocabulary.
///
/// The host maps each onto its wire frame. The variants are the ones the
/// family emits today: a parked call, its settlement, the shared session's
/// lock state and a rotated refresh token.
#[derive(Clone)]
pub enum VaultUpdate {
    /// A call is held; the draft is the card a view draws. The emit's
    /// report says whether an answering subscriber took it; the call parks
    /// either way, and a client that attaches later reads it from
    /// `pending_asks`. Boxed because the draft is far larger than any other
    /// variant, and every update crosses this enum.
    AskPending { key: SessionSlot, draft: Box<VaultDraft> },
    /// A batch of vault calls is held; the draft is the card a view draws. Boxed
    /// for the same size reason as `AskPending`.
    BatchAskPending { key: SessionSlot, draft: Box<forge_primitives::vault::VaultBatchDraft> },
    /// A held call ended, with the ending every client draws.
    AskResolved { key: SessionSlot, id: Uuid, ending: VaultAskEnding },
    /// The shared session locked or unlocked, which every vault card reads.
    LockChanged { locked: bool },
    /// The refresh token rotated and a client holding an enrolment must
    /// rewrite its blob from this. The token is a secret: the update rides
    /// the live socket, no store keeps it, and the copy is zeroized on drop
    /// like the session's own.
    Rotated { refresh_token: zeroize::Zeroizing<String> },
}

/// Hand-written because a rotated refresh token is a secret and must never
/// reach a log line through a `{:?}`.
impl std::fmt::Debug for VaultUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::AskPending { key, draft } => f
                .debug_struct("VaultUpdate::AskPending")
                .field("key", key)
                .field("draft", draft)
                .finish(),
            Self::BatchAskPending { key, draft } => f
                .debug_struct("VaultUpdate::BatchAskPending")
                .field("key", key)
                .field("id", &draft.id)
                .field("actions", &draft.actions.len())
                .finish(),
            Self::AskResolved { key, id, ending } => f
                .debug_struct("VaultUpdate::AskResolved")
                .field("key", key)
                .field("id", id)
                .field("ending", ending)
                .finish(),
            Self::LockChanged { locked } => {
                f.debug_struct("VaultUpdate::LockChanged").field("locked", locked).finish()
            }
            Self::Rotated { .. } => {
                f.write_str("VaultUpdate::Rotated { refresh_token: \"[redacted]\" }")
            }
        }
    }
}

/// Where the family emits its updates. The embedding host implements this;
/// the family never reaches past it.
pub trait VaultEmit: Send + Sync {
    /// Emit one update, reporting whether a subscriber that can answer it
    /// took it. The report does not decide a parked call: the call waits
    /// for the person however many subscribers are attached.
    ///
    /// **The implementation must not re-enter the ask registry.** Every
    /// registration (`register`, `register_intent`, `register_batch`,
    /// `register_batch_intent`) and `rebase` all emit while they hold the
    /// registry's lock, so a restamp cannot overtake a settle and a park-time
    /// frame always precedes a later one; an implementation that read
    /// `VaultAsks` from inside `emit` would deadlock that thread. The
    /// production emit takes the fanout's own state under its own lock and
    /// never reaches the ask registry.
    fn emit(&self, update: VaultUpdate) -> bool;
}

/// What the vault family needs from the host it is registered on.
#[async_trait::async_trait]
pub trait VaultHost: Send + Sync {
    /// The live machine-wide session, or `None` when `[vault]` is not
    /// configured. The session is swapped on a `[vault]` reload, so a
    /// caller re-reads it rather than holding one across a held call.
    fn session(&self) -> Option<std::sync::Arc<VaultSession>>;

    /// The calling seat's working directory, which an attachment path must
    /// resolve inside.
    fn cwd(&self, seat: &SessionSlot) -> Option<PathBuf>;

    /// Whether a session task is currently live for the slot. The default is
    /// true for in-crate mocks; the workspace answers from its live-seat map.
    fn seat_live(&self, _seat: &SessionSlot) -> bool {
        true
    }

    /// The origin of the seat's current browser tab, for a fill's check.
    /// The value is a URL's origin (`https://bank.example`), never a path.
    async fn browser_origin(&self, seat: &SessionSlot) -> Result<String, String>;

    /// **Type a secret into the seat's current tab, in process.** `target`
    /// is a selector; `None` means the focused element. `expected_origin` is
    /// the tab's origin as the facade read it after the card's approval -
    /// never the card's pre-gate copy - and the page checks it in the same
    /// call that types, so a navigation between that read and the typing
    /// types nothing. The value crosses no tool result and no model context.
    async fn browser_fill(
        &self,
        seat: &SessionSlot,
        target: Option<&str>,
        value: &str,
        expected_origin: &str,
    ) -> Result<(), String>;
}

/// Everything the connector can fail with, named so the facade can branch on it
/// without parsing strings. A 401 is the refresh trigger; a 404 names a missing
/// item; a 429 carries the server's retry hint.
#[derive(Debug, Error)]
pub enum VaultError {
    /// The failure class only. A signed download URL carries its token in the
    /// query string, so no error may print the URL it was sent to.
    #[error("request failed: {}", http_class(.0))]
    Http(#[from] reqwest::Error),
    #[error("no unlocked key for organization {0}")]
    MissingKey(String),
    #[error("the account has no private key, so its RSA-wrapped items cannot be opened")]
    MissingPrivateKey,
    #[error("the account's keys changed while unlocked; unlock again")]
    KeyRotated,
    #[error("the account's user key could not be verified; unlock again")]
    KeyUnverifiable,
    #[error("invalid request: {0}")]
    InvalidInput(String),
    #[error("refused attachment URL: {0}")]
    InvalidUrl(String),
    #[error("the attachment is {size} bytes, over the {cap} byte cap")]
    AttachmentTooLarge { size: u64, cap: u64 },
    #[error("vault is locked")]
    Locked,
    /// The identity login refused the credentials: a wrong master password,
    /// or a 2FA code the server would not take. Its own class so a held
    /// card can tell a retypeable refusal from every other unlock failure.
    #[error("the vault refused the login: the master password or 2FA code was not accepted")]
    LoginRefused,
    /// The device release was refused: the enrolment's refresh token is
    /// spent or no longer accepted. A master-password retype fixes it, so
    /// it carries its own class rather than the login's.
    #[error("the vault refused the device unlock")]
    ReleaseRefused,
    #[error("unauthorized")]
    Unauthorized,
    #[error("forbidden: {0}")]
    Forbidden(String),
    #[error("not found: {0}")]
    NotFound(String),
    #[error("rate limited; retry after {retry_after:?} seconds")]
    RateLimited { retry_after: Option<u64> },
    #[error("API error {status}: {body}")]
    Api { status: u16, body: String },
    #[error("crypto error: {0}")]
    Crypto(#[from] anyhow::Error),
    #[error("invalid response: {0}")]
    InvalidResponse(String),
    /// A success status whose body could not be read: the request may have
    /// been carried out, so a retry has to check first.
    #[error("the server answered but the reply could not be read: {}", http_class(.0))]
    UnreadableReply(reqwest::Error),
}

impl VaultError {
    /// Whether the failure was the client's own bound on the server: a
    /// request that timed out or a reply that timed out mid-read. Every other
    /// class is a server answer or a local refusal.
    pub fn is_timeout(&self) -> bool {
        matches!(
            self,
            Self::Http(error) | Self::UnreadableReply(error) if error.is_timeout()
        )
    }
}

fn http_class(error: &reqwest::Error) -> &'static str {
    if error.is_timeout() {
        "timed out"
    } else if error.is_connect() {
        "could not connect"
    } else if error.is_body() {
        "the response body could not be read"
    } else if error.is_decode() {
        "the response could not be decoded"
    } else if error.is_request() {
        "the request could not be sent"
    } else {
        "the request failed"
    }
}
