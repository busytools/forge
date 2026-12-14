//! `forge-gateway` - the account pool: one backend per
//! `forge.toml` `provider` token, plus account selection, health,
//! probe scheduling, backoff, and the inference listener spawned
//! sessions route through.
//!
//! Each [`ProviderBackend`] owns credential resolution, the probe
//! request and its payload mapping. The [`ProviderHost`] port,
//! implemented by forge-agent, is the only process plumbing a backend
//! may reach, so this crate stays HTTP + mapping and is testable
//! offline.
//!
//! [`AccountStateMap`] holds each account's health, usage snapshot and
//! probe schedule; [`Gateway::select_for`] is the one place the account
//! serving a session's model is decided.

pub mod account;
mod anthropic;
pub mod binding;
mod codex;
pub mod forward;
pub mod helpers;
pub mod listener;
mod openrouter;
pub mod pool;
pub mod rotation;
pub mod selection;
pub mod splice;
mod zai;

use std::collections::HashMap;
use std::time::Duration;

use async_trait::async_trait;
pub use forge_primitives::account::Provider;
pub use forge_primitives::account::ProviderRouting;
pub use forge_primitives::usage::UsageSnapshot;
pub use forge_primitives::usage::UsageSourceKind;
pub use forge_primitives::usage::oauth::OauthUsageError;

pub use crate::account::{
    AccountKey, AccountState, AccountStateMap, LoadingState, UsageFetchStatus, auth_for,
};
pub use crate::anthropic::{Anthropic, CLAUDE_CODE_OAUTH_TOKEN_ENV, token_bearer};
pub use crate::codex::Codex;
pub use crate::forward::{Gateway, SelectFailure};
pub use crate::openrouter::Openrouter;
pub use crate::pool::AccountPool;
pub use crate::zai::Zai;

/// Everything a backend may read about one account. `env` is the
/// merged global `[env]` + `[accounts.env]` block; the merge happens
/// in forge-workspace config load and stays there.
pub struct AccountEnv<'a> {
    pub env: &'a HashMap<String, String>,
}

/// Why a probe did not produce a snapshot: a credential miss, a wire
/// error class from the round-trip, or a 200 whose body maps to
/// nothing.
#[derive(Debug, thiserror::Error)]
pub enum ProbeError {
    #[error("no CLAUDE_CODE_OAUTH_TOKEN in the account env")]
    NoCredentials,
    #[error(transparent)]
    Fetch(#[from] OauthUsageError),
    #[error("probe returned 200 but the body maps to nothing: {0}")]
    Unmappable(String),
}

impl ProbeError {
    /// The plan windows a rate-limited probe still carried, if any: a 429
    /// is a reading, and it is the one that says which window is spent.
    pub fn rate_limited_snapshot(&self) -> Option<&UsageSnapshot> {
        match self {
            Self::Fetch(OauthUsageError::RateLimited { snapshot, .. }) => snapshot.as_deref(),
            Self::NoCredentials | Self::Fetch(_) | Self::Unmappable(_) => None,
        }
    }
}

/// The host port, implemented by forge-agent. The only process
/// plumbing a backend may reach, so the crate stays HTTP + mapping and
/// is testable offline.
#[async_trait]
pub trait ProviderHost: Send + Sync {
    /// A reqwest client with the NODE_EXTRA_CA_CERTS roots applied
    /// and the caller's timeout baked in.
    fn http_client(&self, timeout: Duration) -> Result<reqwest::Client, String>;
    /// The same client for a streamed response: the NODE_EXTRA_CA_CERTS
    /// roots applied, `connect_timeout` bounding the connect and the TLS
    /// handshake, and `idle_timeout` bounding each read. The idle bound
    /// covers the wait for the response headers and then resets on every
    /// chunk; a streamed inference response has no known length, so the
    /// total deadline [`ProviderHost::http_client`] bakes in would cut a
    /// healthy long turn, while an idle bound still ends one whose
    /// upstream has stopped producing bytes.
    fn streaming_http_client(
        &self,
        connect_timeout: Duration,
        idle_timeout: Duration,
    ) -> Result<reqwest::Client, String>;
    /// `claude-code/<version>`, resolved by one `claude --version`
    /// shell-out per process and cached, off the async runtime via
    /// spawn_blocking. Err preserves the probe's UaProbe failure
    /// class.
    async fn user_agent(&self) -> Result<String, String>;
}

/// One backend per `forge.toml` `provider` token. The impls are
/// stateless unit structs; per-account state arrives through
/// [`AccountEnv`], never through `self`.
#[async_trait]
pub trait ProviderBackend: Send + Sync {
    /// The token this backend serves; the registry keys on it.
    fn token(&self) -> Provider;

    /// One probe round-trip: credential resolution, URL derivation,
    /// headers, status classification, payload-to-snapshot mapping.
    /// Strict-vs-lenient mapping lives in the impls, not in a flag.
    async fn probe(
        &self,
        account: &AccountEnv<'_>,
        host: &dyn ProviderHost,
    ) -> Result<UsageSnapshot, ProbeError>;

    /// The source kind this backend's probe stamps on the snapshots
    /// it returns.
    fn source(&self) -> UsageSourceKind;
}

static ANTHROPIC: Anthropic = Anthropic;
static CODEX: Codex = Codex;
static OPENROUTER: Openrouter = Openrouter;
static ZAI: Zai = Zai;
static BACKENDS: &[&dyn ProviderBackend] = &[&ANTHROPIC, &CODEX, &OPENROUTER, &ZAI];

/// The backend registered for `token`. Every `Provider` variant
/// resolves; the Option keeps the trait open for a token whose
/// backend is not worth a probe.
pub fn backend(token: Provider) -> Option<&'static dyn ProviderBackend> {
    match token {
        Provider::Anthropic => Some(&ANTHROPIC),
        Provider::Codex => Some(&CODEX),
        Provider::Openrouter => Some(&OPENROUTER),
        Provider::Zai => Some(&ZAI),
    }
}

/// Every registered backend.
pub fn all() -> &'static [&'static dyn ProviderBackend] {
    BACKENDS
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_round_trips_every_registered_backend() {
        for entry in all() {
            let resolved = backend(entry.token());
            assert_eq!(
                resolved.map(ProviderBackend::token),
                Some(entry.token()),
                "backend() must resolve every backend all() lists",
            );
        }
    }

    /// Every token a user may write in `forge.toml` resolves to a
    /// backend. A missing registration is invisible at the callers:
    /// their fallbacks render Unknown forever, and the debug_assert
    /// guarding them compiles out in release.
    #[test]
    fn backend_resolves_every_accepted_token() {
        for token in Provider::ACCEPTED.split(',').map(str::trim) {
            let provider: Provider =
                serde_json::from_str(token).expect("an ACCEPTED token parses to a Provider");
            assert!(
                backend(provider).is_some(),
                "{provider:?} is accepted by config but has no backend registered",
            );
        }
    }
}
