//! Session registration: the binding of `(org, project, session)` to
//! an account, and the env set a child is stamped with.
//!
//! The child never holds a real credential. Its `ANTHROPIC_BASE_URL`
//! points at this listener with the three routing segments in the
//! path, and the credential it does hold is a dummy delivered in
//! `ANTHROPIC_AUTH_TOKEN` for every provider. The gateway reads the
//! real credential from the variable `credential_variable_for` names
//! for the account's provider and attaches it upstream.
//!
//! The child's env always carries the dummy in `ANTHROPIC_AUTH_TOKEN`
//! and an explicit empty `CLAUDE_CODE_OAUTH_TOKEN` and
//! `ANTHROPIC_API_KEY`, so an inherited value from the server
//! environment cannot reach the child.

use std::collections::{HashMap, HashSet, VecDeque};

use forge_primitives::account::Provider;
use parking_lot::Mutex;

use crate::account::AccountKey;

/// What the CLI sends when it has no real credential. Authorises
/// nothing upstream; the gateway replaces it before forwarding.
pub const DUMMY_CREDENTIAL: &str = "forge-gateway-unused";

pub(crate) const OAUTH_VARIABLE: &str = "CLAUDE_CODE_OAUTH_TOKEN";
pub(crate) const AUTH_TOKEN_VARIABLE: &str = "ANTHROPIC_AUTH_TOKEN";
const API_KEY_VARIABLE: &str = "ANTHROPIC_API_KEY";
const ALT_BASE_URL_VARIABLE: &str = "CLAUDE_CODE_API_BASE_URL";
const BASE_URL_VARIABLE: &str = "ANTHROPIC_BASE_URL";

/// One spawn's registration: who owns the session and where it sits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registration {
    pub org: String,
    pub project: String,
    pub session: String,
    pub account: AccountKey,
    pub provider: Provider,
}

/// The env a child is stamped with, in insertion order.
#[derive(Clone, PartialEq, Eq)]
pub struct EnvSet(pub Vec<(String, String)>);

/// Hand-written because the set carries live values for the keys the
/// gateway does not own; only the key names may print.
impl std::fmt::Debug for EnvSet {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let pairs: Vec<(&str, &str)> =
            self.0.iter().map(|(key, _)| (key.as_str(), "[redacted]")).collect();
        f.debug_tuple("EnvSet").field(&pairs).finish()
    }
}

impl EnvSet {
    pub fn into_map(self) -> HashMap<String, String> {
        self.0.into_iter().collect()
    }

    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
    }
}

/// The most closed-session tombstones kept; beyond it the oldest is
/// evicted so a long-running server's closed set stays bounded.
const MAX_CLOSED_TOMBSTONES: usize = 4096;

/// The session bindings, keyed by the three routing segments, plus the
/// triples a close marked so a late bind cannot resurrect them: a released
/// session's triple, and the id a respawn replaced.
#[derive(Default)]
struct BindingState {
    by_session: HashMap<(String, String, String), AccountKey>,
    closed: HashSet<(String, String, String)>,
    closed_order: VecDeque<(String, String, String)>,
}

impl BindingState {
    /// Close one triple: drop its binding and remember it, evicting the
    /// oldest tombstone once the cap is exceeded.
    fn close_segment(&mut self, segments: (String, String, String)) {
        self.by_session.remove(&segments);
        if !self.closed.insert(segments.clone()) {
            return;
        }
        // Re-inserting at the back keeps this triple's order entry the
        // one eviction counts, never an older entry.
        self.closed_order.retain(|entry| entry != &segments);
        self.closed_order.push_back(segments);
        while self.closed.len() > MAX_CLOSED_TOMBSTONES {
            let Some(oldest) = self.closed_order.pop_front() else {
                break;
            };
            self.closed.remove(&oldest);
        }
    }

    /// Clear one closed mark and drop its place in the eviction order, so
    /// the order queue stays bounded with the set.
    fn clear_closed(&mut self, segments: &(String, String, String)) {
        self.closed.remove(segments);
        self.closed_order.retain(|entry| entry != segments);
    }
}

/// The session bindings, keyed by the three routing segments.
#[derive(Default)]
pub struct Bindings {
    state: Mutex<BindingState>,
}

/// The outcome of a compare-and-insert for one session triple: an open
/// unbound triple takes the account, an occupied one keeps what it
/// already holds, and a closed one refuses the insert.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InsertOutcome {
    /// The triple was open and unbound; `account` is now bound.
    Inserted,
    /// The triple already named an account, returned unchanged.
    Occupied(AccountKey),
    /// The triple is closed; nothing was bound.
    Closed,
}

impl Bindings {
    /// The env set a child is stamped with for `registration`, derived
    /// from the account's real env. The five gateway-owned keys are
    /// stamped fresh; every other key rides through untouched.
    pub fn registration_env(
        registration: &Registration,
        listener_base: &str,
        account_env: &HashMap<String, String>,
    ) -> EnvSet {
        let mut env: Vec<(String, String)> = account_env
            .iter()
            .map(|(k, v)| (k.clone(), v.clone()))
            .filter(|(k, _)| {
                k != BASE_URL_VARIABLE
                    && k != ALT_BASE_URL_VARIABLE
                    && k != OAUTH_VARIABLE
                    && k != AUTH_TOKEN_VARIABLE
                    && k != API_KEY_VARIABLE
            })
            .collect();
        for (key, value) in stamped_gateway_keys(registration, listener_base) {
            if let Some(slot) = env.iter_mut().find(|(k, _)| *k == key) {
                slot.1 = value;
            } else {
                env.push((key, value));
            }
        }
        EnvSet(env)
    }

    /// Publish `registration`'s binding: clear the closed mark for its
    /// triple and insert the account, under one state lock.
    pub fn bind_registration(&self, registration: &Registration) {
        let segments =
            (registration.org.clone(), registration.project.clone(), registration.session.clone());
        let mut state = self.state.lock();
        state.clear_closed(&segments);
        state.by_session.insert(segments, registration.account.clone());
    }

    /// Register `registration` and derive the env set its child is
    /// stamped with, from the account's real env. Re-registering the
    /// same three segments replaces the prior binding, so a respawned
    /// CLI answers to this generation of the session, not the last. It
    /// clears the closed mark for the triple it binds.
    pub fn register(
        &self,
        registration: &Registration,
        listener_base: &str,
        account_env: &HashMap<String, String>,
    ) -> EnvSet {
        self.bind_registration(registration);
        Self::registration_env(registration, listener_base, account_env)
    }

    /// Re-register `registration` and return ONLY the non-empty
    /// gateway-owned keys for a respawn's launch-settings overrides:
    /// the base URL naming this listener, the alt base-url slot, and
    /// the dummy in `ANTHROPIC_AUTH_TOKEN`. The forced-empty API key and
    /// the empty OAuth variable are stamped at cold spawn and stay in
    /// the bridge env map, so their empty values keep overriding any
    /// inherited environment on respawn too. The account and project
    /// env already live in the bridge from the original spawn, so
    /// carrying the whole env here would let a key declared in both
    /// layers revert to its account value.
    ///
    /// `registration.session` is the segment the respawned child runs
    /// under; `replaced_session` is the one the child it replaces ran
    /// under, dropped and closed under the same lock as the insert, so
    /// no lookup lands between the two. Without that close a session
    /// keeps one binding for every id it has ever held, and a late bind
    /// could resurrect the id it left. A respawn clears the closed mark
    /// for the triple it binds; when `replaced_session` is that same
    /// segment the respawn keeps it: the mark is cleared and the binding
    /// reinserted, never closed.
    pub fn respawn_env_overrides(
        &self,
        registration: &Registration,
        replaced_session: &str,
        listener_base: &str,
    ) -> HashMap<String, String> {
        {
            let mut state = self.state.lock();
            let segments = (
                registration.org.clone(),
                registration.project.clone(),
                registration.session.clone(),
            );
            state.clear_closed(&segments);
            let replaced = (
                registration.org.clone(),
                registration.project.clone(),
                replaced_session.to_owned(),
            );
            if replaced != segments {
                state.close_segment(replaced);
            }
            state.by_session.insert(segments, registration.account.clone());
        }
        stamped_gateway_keys(registration, listener_base)
            .into_iter()
            .filter(|(_, value)| !value.is_empty())
            .collect()
    }

    /// The account bound to the three routing segments, if any.
    pub fn binding_for(&self, org: &str, project: &str, session: &str) -> Option<AccountKey> {
        self.state
            .lock()
            .by_session
            .get(&(org.to_owned(), project.to_owned(), session.to_owned()))
            .cloned()
    }

    /// Whether the three routing segments carry a closed mark, so a
    /// forward answers 410 without selecting an account.
    pub fn is_closed(&self, org: &str, project: &str, session: &str) -> bool {
        self.state.lock().closed.contains(&(org.to_owned(), project.to_owned(), session.to_owned()))
    }

    /// Remove and return the binding for the three routing segments,
    /// read and removed under one acquisition. A caller that acts on
    /// what it read - cooling the account it has proved exhausted - must
    /// not race a re-bind of the same triple between the two, or it
    /// cools one account and drops another's binding.
    pub fn take_binding(&self, org: &str, project: &str, session: &str) -> Option<AccountKey> {
        self.state.lock().by_session.remove(&(
            org.to_owned(),
            project.to_owned(),
            session.to_owned(),
        ))
    }

    /// Bind a selected account to the three routing segments. Returns
    /// whether the binding was inserted; a triple a release or a
    /// respawn's replaced id closed stays unbound until a fresh
    /// registration or respawn for that triple clears the mark. The
    /// closed-mark set keeps the most recent 4096 triples; an older mark
    /// is evicted, so a bind for it is accepted again.
    pub fn bind(&self, org: &str, project: &str, session: &str, account: AccountKey) -> bool {
        let segments = (org.to_owned(), project.to_owned(), session.to_owned());
        let mut state = self.state.lock();
        if state.closed.contains(&segments) {
            return false;
        }
        state.by_session.insert(segments, account);
        true
    }

    /// Bind `account` to the three routing segments only while the triple
    /// is open and unbound, under one state lock. An already-bound triple
    /// returns its existing account so a route serves the binding that won
    /// instead of overwriting it; a closed triple refuses the insert.
    pub fn insert_if_absent(
        &self,
        org: &str,
        project: &str,
        session: &str,
        account: AccountKey,
    ) -> InsertOutcome {
        let segments = (org.to_owned(), project.to_owned(), session.to_owned());
        let mut state = self.state.lock();
        if state.closed.contains(&segments) {
            return InsertOutcome::Closed;
        }
        if let Some(existing) = state.by_session.get(&segments) {
            return InsertOutcome::Occupied(existing.clone());
        }
        state.by_session.insert(segments, account);
        InsertOutcome::Inserted
    }

    /// Drop the binding, so the session's next request selects again.
    pub fn unbind(&self, org: &str, project: &str, session: &str) {
        self.state.lock().by_session.remove(&(
            org.to_owned(),
            project.to_owned(),
            session.to_owned(),
        ));
    }

    /// Drop the binding for the three routing segments only when it
    /// still names `account`, so a concurrent re-bind to another account
    /// keeps its binding. Returns whether the binding was removed.
    pub fn unbind_if_account(
        &self,
        org: &str,
        project: &str,
        session: &str,
        account: &AccountKey,
    ) -> bool {
        let segments = (org.to_owned(), project.to_owned(), session.to_owned());
        let mut state = self.state.lock();
        if state.by_session.get(&segments) != Some(account) {
            return false;
        }
        state.by_session.remove(&segments);
        true
    }

    /// Replace the binding for the three routing segments only when it
    /// still names `expected` and the triple is not closed, under one
    /// state lock. A rebind or rollback uses this so a respawn or route
    /// bind that moved the binding in between is never clobbered. Returns
    /// whether `new` was bound.
    pub fn replace_if(
        &self,
        org: &str,
        project: &str,
        session: &str,
        expected: &AccountKey,
        new: AccountKey,
    ) -> bool {
        let segments = (org.to_owned(), project.to_owned(), session.to_owned());
        let mut state = self.state.lock();
        if state.closed.contains(&segments) || state.by_session.get(&segments) != Some(expected) {
            return false;
        }
        state.by_session.insert(segments, new);
        true
    }

    /// Drop the binding and close the triple, so a late request cannot
    /// re-bind a released session. A fresh registration or respawn for
    /// that triple clears the mark; the set keeps the most recent 4096
    /// closed triples and evicts the oldest beyond that. Together with
    /// the replaced id a respawn closes, this is the only source of
    /// closed marks.
    pub fn close(&self, org: &str, project: &str, session: &str) {
        let segments = (org.to_owned(), project.to_owned(), session.to_owned());
        self.state.lock().close_segment(segments);
    }

    /// Drop every binding onto `account`, so those sessions select
    /// again. The usage probe knows only the account it proved
    /// exhausted.
    pub fn unbind_for_account(&self, account: &AccountKey) {
        self.state.lock().by_session.retain(|_, bound| bound != account);
    }
}

/// The five gateway-owned keys, stamped fresh for `registration`:
/// every other env key composes per the documented precedence, these
/// five are the gateway's alone.
fn stamped_gateway_keys(registration: &Registration, listener_base: &str) -> Vec<(String, String)> {
    let base_url = format!(
        "{}/{}/{}/{}",
        listener_base, registration.org, registration.project, registration.session
    );
    vec![
        (BASE_URL_VARIABLE.to_owned(), base_url.clone()),
        (ALT_BASE_URL_VARIABLE.to_owned(), base_url),
        (AUTH_TOKEN_VARIABLE.to_owned(), DUMMY_CREDENTIAL.to_owned()),
        (API_KEY_VARIABLE.to_owned(), String::new()),
        (OAUTH_VARIABLE.to_owned(), String::new()),
    ]
}

/// The variable an account's real credential lives in. The one home
/// for the rule: the config load maps the flat token onto it, the
/// forward leg reads the real credential back out of it, and the
/// settings catalogue reports it. The child's dummy always travels in
/// `ANTHROPIC_AUTH_TOKEN`, whichever provider the account uses.
pub fn credential_variable_for(provider: Provider) -> &'static str {
    if provider.uses_base_url() { AUTH_TOKEN_VARIABLE } else { OAUTH_VARIABLE }
}

/// The credential variables a removal card masks in the removed account's
/// record, and the credential half of the env keys the loader drops from
/// env layers: the loader maps an account's flat token onto one of these
/// (`credential_variable_for`) and never injects `ANTHROPIC_API_KEY`.
/// `ANTHROPIC_BASE_URL` is a gateway key but not a credential, so it is
/// not here.
pub const CREDENTIAL_ENV_VARIABLES: [&str; 3] =
    [OAUTH_VARIABLE, AUTH_TOKEN_VARIABLE, API_KEY_VARIABLE];

#[cfg(test)]
mod tests {
    use super::*;

    fn anthropic_env() -> HashMap<String, String> {
        HashMap::from([
            ("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), "real-oauth-token".to_owned()),
            ("CLAUDE_CODE_MAX_CONTEXT_TOKENS".to_owned(), "1000000".to_owned()),
        ])
    }

    fn base_url_env() -> HashMap<String, String> {
        HashMap::from([
            ("ANTHROPIC_BASE_URL".to_owned(), "https://openrouter.ai/api".to_owned()),
            ("ANTHROPIC_AUTH_TOKEN".to_owned(), "real-openrouter-key".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), String::new()),
        ])
    }

    fn registration(provider: Provider) -> Registration {
        Registration {
            org: "Busytools".to_owned(),
            project: "forge".to_owned(),
            session: "session-1".to_owned(),
            account: AccountKey("OpenRouter".to_owned()),
            provider,
        }
    }

    fn env_contains_secret(env: &EnvSet, secret: &str) -> bool {
        env.0.iter().any(|(_, v)| v.contains(secret))
    }

    /// The base URL is a gateway key, not a credential, so it must never be
    /// masked; the credential list excludes it. The three members' masking
    /// and drop behaviour is pinned by the account-removal and env-layer
    /// tests.
    #[test]
    fn the_credential_env_variables_exclude_the_base_url() {
        // A base URL is a gateway key, not a credential, so it must never be
        // masked.
        assert!(
            !CREDENTIAL_ENV_VARIABLES.contains(&"ANTHROPIC_BASE_URL"),
            "ANTHROPIC_BASE_URL is a gateway key but not a credential",
        );
    }

    #[test]
    fn the_base_url_is_always_the_listener_with_the_three_segments() {
        let bindings = Bindings::default();
        let env = bindings.register(
            &registration(Provider::Openrouter),
            "http://127.0.0.1:8787",
            &base_url_env(),
        );
        assert_eq!(
            env.get("ANTHROPIC_BASE_URL"),
            Some("http://127.0.0.1:8787/Busytools/forge/session-1"),
            "the three routing segments ride the stamped base URL",
        );
    }

    #[test]
    fn a_base_url_account_gets_its_dummy_in_the_auth_token_variable() {
        let bindings = Bindings::default();
        let env = bindings.register(
            &registration(Provider::Openrouter),
            "http://127.0.0.1:8787",
            &base_url_env(),
        );
        assert_eq!(
            env.get("ANTHROPIC_AUTH_TOKEN"),
            Some(DUMMY_CREDENTIAL),
            "the dummy travels in ANTHROPIC_AUTH_TOKEN",
        );
        assert_eq!(
            env.get("CLAUDE_CODE_OAUTH_TOKEN"),
            Some(""),
            "the OAuth variable is stamped empty for every provider so no inherited value \
             reaches the child",
        );
        assert!(
            !env_contains_secret(&env, "real-openrouter-key"),
            "the real credential never reaches the child",
        );
    }

    #[test]
    fn an_anthropic_account_gets_its_dummy_in_the_auth_token_variable() {
        let bindings = Bindings::default();
        let env = bindings.register(
            &registration(Provider::Anthropic),
            "http://127.0.0.1:8787",
            &anthropic_env(),
        );
        assert_eq!(
            env.get("ANTHROPIC_AUTH_TOKEN"),
            Some(DUMMY_CREDENTIAL),
            "the child's dummy travels in ANTHROPIC_AUTH_TOKEN for every provider",
        );
        assert_eq!(
            env.get("CLAUDE_CODE_OAUTH_TOKEN"),
            Some(""),
            "the OAuth variable is stamped empty so no inherited value reaches the child",
        );
        assert!(
            !env_contains_secret(&env, "real-oauth-token"),
            "the real token never reaches the child"
        );
    }

    #[test]
    fn an_anthropic_account_never_passes_a_stray_credential_to_the_child() {
        let bindings = Bindings::default();
        let mut env = anthropic_env();
        env.insert("ANTHROPIC_AUTH_TOKEN".to_owned(), "stray-base-url-key".to_owned());
        let stamped =
            bindings.register(&registration(Provider::Anthropic), "http://127.0.0.1:8787", &env);
        assert_eq!(
            stamped.get("ANTHROPIC_AUTH_TOKEN"),
            Some(DUMMY_CREDENTIAL),
            "a stray value in the child's credential variable is replaced by the dummy",
        );
        assert_eq!(
            stamped.get("CLAUDE_CODE_OAUTH_TOKEN"),
            Some(""),
            "the OAuth variable is stamped empty so no inherited value reaches the child",
        );
        assert!(
            !env_contains_secret(&stamped, "stray-base-url-key")
                && !env_contains_secret(&stamped, "real-oauth-token"),
            "a real credential never reaches the child",
        );
    }

    #[test]
    fn the_api_key_is_forced_empty() {
        let bindings = Bindings::default();
        let env = bindings.register(
            &registration(Provider::Openrouter),
            "http://127.0.0.1:8787",
            &base_url_env(),
        );
        assert_eq!(
            env.get("ANTHROPIC_API_KEY"),
            Some(""),
            "an empty x-api-key source is the same as unset"
        );
    }

    #[test]
    fn the_alt_base_url_is_never_left_pointing_elsewhere() {
        let bindings = Bindings::default();
        let mut env_with_alt = base_url_env();
        env_with_alt
            .insert("CLAUDE_CODE_API_BASE_URL".to_owned(), "http://localhost:18765".to_owned());
        let env = bindings.register(
            &registration(Provider::Openrouter),
            "http://127.0.0.1:8787",
            &env_with_alt,
        );
        assert_eq!(
            env.get("CLAUDE_CODE_API_BASE_URL"),
            Some("http://127.0.0.1:8787/Busytools/forge/session-1"),
            "the lower-precedence variable must not bypass the redirect",
        );
    }

    #[test]
    fn unrelated_env_passes_through_verbatim() {
        let bindings = Bindings::default();
        let env = bindings.register(
            &registration(Provider::Anthropic),
            "http://127.0.0.1:8787",
            &anthropic_env(),
        );
        assert_eq!(
            env.get("CLAUDE_CODE_MAX_CONTEXT_TOKENS"),
            Some("1000000"),
            "an unrelated env key rides through untouched",
        );
    }

    #[test]
    fn reregistration_replaces_the_prior_binding() {
        let bindings = Bindings::default();
        let mut first = registration(Provider::Openrouter);
        first.account = AccountKey("OldAccount".to_owned());
        bindings.register(&first, "http://127.0.0.1:8787", &base_url_env());
        bindings.register(
            &registration(Provider::Openrouter),
            "http://127.0.0.1:8787",
            &base_url_env(),
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("OpenRouter".to_owned())),
            "a respawn's registration replaces the previous generation's binding",
        );
    }

    #[test]
    fn a_respawn_binding_names_the_segment_the_child_runs_under() {
        let bindings = Bindings::default();
        bindings.register(
            &registration(Provider::Anthropic),
            "http://127.0.0.1:8787",
            &anthropic_env(),
        );
        let mut respawned = registration(Provider::Anthropic);
        respawned.session = "session-2".to_owned();

        let overrides =
            bindings.respawn_env_overrides(&respawned, "session-1", "http://127.0.0.1:8787");

        assert_eq!(
            overrides.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:8787/Busytools/forge/session-2"),
            "the respawned child's base URL names the id it runs under",
        );
        assert_eq!(
            overrides.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
            Some(DUMMY_CREDENTIAL),
            "the respawned child keeps the dummy in ANTHROPIC_AUTH_TOKEN",
        );
        assert_eq!(
            overrides.get("ANTHROPIC_API_KEY"),
            None,
            "the forced-empty API key stays in the bridge env map, not the respawn overrides",
        );
        assert_eq!(
            overrides.get("CLAUDE_CODE_OAUTH_TOKEN"),
            None,
            "the empty OAuth variable stays in the bridge env map, not the respawn overrides",
        );
        assert_eq!(
            overrides.len(),
            3,
            "only the non-empty gateway-owned keys are respawn overrides",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-2"),
            Some(AccountKey("OpenRouter".to_owned())),
            "the binding moves to the new segment",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the id the session left behind keeps no binding",
        );
    }

    #[test]
    fn an_unregistered_session_has_no_binding() {
        let bindings = Bindings::default();
        assert_eq!(bindings.binding_for("Busytools", "forge", "ghost"), None);
    }

    #[test]
    fn a_closed_session_refuses_a_late_bind_until_it_registers_again() {
        let bindings = Bindings::default();
        assert!(
            bindings.bind("Busytools", "forge", "session-1", AccountKey("OpenRouter".to_owned()),),
            "bind inserts an open triple",
        );
        bindings.close("Busytools", "forge", "session-1");
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "close removes the binding",
        );
        assert!(
            !bindings.bind("Busytools", "forge", "session-1", AccountKey("Late".to_owned())),
            "a late bind for a closed triple is refused",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "a late bind for a closed triple stays unbound",
        );
        bindings.register(
            &registration(Provider::Anthropic),
            "http://127.0.0.1:8787",
            &anthropic_env(),
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("OpenRouter".to_owned())),
            "register clears the closed mark and binds again",
        );
        assert!(
            bindings.bind("Busytools", "forge", "session-1", AccountKey("Fresh".to_owned())),
            "register clears the closed mark, so a fresh bind is accepted",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("Fresh".to_owned())),
            "the binding reflects the fresh bind",
        );
    }

    #[test]
    fn insert_if_absent_inserts_only_an_open_unbound_triple() {
        let bindings = Bindings::default();
        let first = AccountKey("OpenRouter".to_owned());
        let second = AccountKey("Anthropic".to_owned());
        assert_eq!(
            bindings.insert_if_absent("Busytools", "forge", "session-1", first.clone()),
            InsertOutcome::Inserted,
            "an open unbound triple takes the insert",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            Some(first.clone()),
            "the inserted account is bound",
        );
        assert_eq!(
            bindings.insert_if_absent("Busytools", "forge", "session-1", second.clone()),
            InsertOutcome::Occupied(first.clone()),
            "an occupied triple returns its existing account instead of overwriting it",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            Some(first),
            "the existing binding stays",
        );
        bindings.close("Busytools", "forge", "session-1");
        assert_eq!(
            bindings.insert_if_absent("Busytools", "forge", "session-1", second),
            InsertOutcome::Closed,
            "a closed triple refuses the insert",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "a closed triple stays unbound",
        );
    }

    #[test]
    fn unbind_if_account_only_removes_the_matching_account() {
        let bindings = Bindings::default();
        let bound = AccountKey("OpenRouter".to_owned());
        bindings.bind("Busytools", "forge", "session-1", bound.clone());
        assert!(
            !bindings.unbind_if_account(
                "Busytools",
                "forge",
                "session-1",
                &AccountKey("Other".to_owned()),
            ),
            "a different account leaves the binding in place",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            Some(bound.clone()),
            "the binding still names the original account",
        );
        assert!(
            bindings.unbind_if_account("Busytools", "forge", "session-1", &bound),
            "the matching account clears the binding",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the cleared binding is gone",
        );
    }

    #[test]
    fn replace_if_binds_only_while_the_binding_still_matches() {
        let bindings = Bindings::default();
        let bound = AccountKey("OpenRouter".to_owned());
        let next = AccountKey("Anthropic".to_owned());
        bindings.bind("Busytools", "forge", "session-1", bound.clone());
        assert!(
            bindings.replace_if("Busytools", "forge", "session-1", &bound, next.clone()),
            "a matching binding is replaced",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            Some(next.clone()),
            "the replacement lands",
        );
        assert!(
            !bindings.replace_if(
                "Busytools",
                "forge",
                "session-1",
                &bound,
                AccountKey("Third".to_owned()),
            ),
            "a stale expectation is refused",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            Some(next.clone()),
            "the refused replace leaves the live binding",
        );
        bindings.close("Busytools", "forge", "session-1");
        assert!(
            !bindings.replace_if(
                "Busytools",
                "forge",
                "session-1",
                &next,
                AccountKey("Third".to_owned()),
            ),
            "a closed triple refuses the replace",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the closed triple stays unbound",
        );
    }

    #[test]
    fn the_closed_tombstone_set_stays_bounded() {
        let bindings = Bindings::default();
        let session = |index: usize| format!("closed-{index}");
        let newest = MAX_CLOSED_TOMBSTONES;
        for index in 0..=newest {
            bindings.close("Busytools", "forge", &session(index));
        }
        assert!(
            bindings.bind("Busytools", "forge", &session(0), AccountKey("Late".to_owned())),
            "the oldest tombstone is evicted once the cap is exceeded",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", &session(0)),
            Some(AccountKey("Late".to_owned())),
            "the evicted triple binds again",
        );
        assert!(
            !bindings.bind("Busytools", "forge", &session(newest), AccountKey("Late".to_owned()),),
            "the newest tombstone stays refused",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", &session(newest)),
            None,
            "the newest closed triple keeps no binding",
        );

        // Clearing a mark leaves no order entry behind: repeated close and
        // register cycles over distinct triples must not grow the queue.
        let cleared = Bindings::default();
        for index in 0..=MAX_CLOSED_TOMBSTONES {
            let session = format!("cleared-{index}");
            cleared.close("Busytools", "forge", &session);
            cleared.register(
                &Registration {
                    org: "Busytools".to_owned(),
                    project: "forge".to_owned(),
                    session,
                    account: AccountKey("OpenRouter".to_owned()),
                    provider: Provider::Anthropic,
                },
                "http://127.0.0.1:8787",
                &anthropic_env(),
            );
        }
        let state = cleared.state.lock();
        assert!(
            state.closed.is_empty() && state.closed_order.is_empty(),
            "clearing a mark removes its order entry too: {} closed, {} ordered",
            state.closed.len(),
            state.closed_order.len(),
        );
        drop(state);

        // A triple cleared and closed again takes the newest position in
        // the eviction order, so closing more tombstones drops older ones
        // and keeps this triple refused.
        let recency = Bindings::default();
        let recency_session = "recency-session";
        recency.close("Busytools", "forge", recency_session);
        recency.register(
            &Registration {
                org: "Busytools".to_owned(),
                project: "forge".to_owned(),
                session: recency_session.to_owned(),
                account: AccountKey("OpenRouter".to_owned()),
                provider: Provider::Anthropic,
            },
            "http://127.0.0.1:8787",
            &anthropic_env(),
        );
        for index in 0..MAX_CLOSED_TOMBSTONES - 1 {
            recency.close("Busytools", "forge", &session(index));
        }
        recency.close("Busytools", "forge", recency_session);
        recency.close("Busytools", "forge", &session(MAX_CLOSED_TOMBSTONES - 1));
        assert!(
            !recency.bind("Busytools", "forge", recency_session, AccountKey("Late".to_owned())),
            "the recently re-closed triple survives eviction",
        );
        assert!(
            recency.state.lock().closed_order.len() <= MAX_CLOSED_TOMBSTONES,
            "the closed order queue stays bounded with the tombstone set",
        );
    }

    #[test]
    fn a_respawn_binding_clears_a_closed_mark() {
        let bindings = Bindings::default();
        bindings.close("Busytools", "forge", "session-2");
        let mut respawned = registration(Provider::Anthropic);
        respawned.session = "session-2".to_owned();
        bindings.respawn_env_overrides(&respawned, "session-1", "http://127.0.0.1:8787");
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-2"),
            Some(AccountKey("OpenRouter".to_owned())),
            "respawn_env_overrides clears the closed mark for the segment it binds",
        );
        assert!(
            bindings.bind("Busytools", "forge", "session-2", AccountKey("Fresh".to_owned())),
            "respawn_env_overrides clears the closed mark, so a fresh bind is accepted",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-2"),
            Some(AccountKey("Fresh".to_owned())),
            "the binding reflects the fresh bind",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the replaced segment stays unbound",
        );
        bindings.bind("Busytools", "forge", "session-1", AccountKey("Late".to_owned()));
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "a late bind for the replaced session id is refused after respawn",
        );
    }

    #[test]
    fn a_respawn_onto_the_same_session_id_keeps_the_binding_open() {
        let bindings = Bindings::default();
        bindings.register(
            &registration(Provider::Anthropic),
            "http://127.0.0.1:8787",
            &anthropic_env(),
        );
        let respawned = registration(Provider::Anthropic);
        let overrides =
            bindings.respawn_env_overrides(&respawned, "session-1", "http://127.0.0.1:8787");
        assert_eq!(
            overrides.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some("http://127.0.0.1:8787/Busytools/forge/session-1"),
            "the same-id respawn still names the segment the child runs under",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("OpenRouter".to_owned())),
            "the same-id respawn keeps the segment bound",
        );
        assert!(
            bindings.bind("Busytools", "forge", "session-1", AccountKey("Next".to_owned())),
            "the same-id respawn does not close the segment it keeps",
        );
        assert_eq!(
            bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("Next".to_owned())),
            "the binding reflects the fresh bind",
        );
    }

    /// The set carries live values for the keys the gateway does not
    /// own, so only the key names may print.
    #[test]
    fn a_value_never_reaches_the_env_set_debug_output() {
        let set = EnvSet(vec![
            ("MY_API_KEY".to_owned(), "env-set-supersecret".to_owned()),
            ("ANTHROPIC_BASE_URL".to_owned(), "http://127.0.0.1:8787/x".to_owned()),
        ]);
        let rendered = format!("{set:?}");
        assert!(!rendered.contains("env-set-supersecret"), "the stamped value leaked: {rendered}");
        assert!(rendered.contains("MY_API_KEY"), "the key name stays readable: {rendered}");
    }
}
