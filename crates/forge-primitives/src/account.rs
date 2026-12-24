//! Account identity shapes shared across the forge crates.

use serde::{Deserialize, Serialize};

/// Forge's own view of the active account.
///
/// This struct is forge-internal: it names the active account from
/// `forge.toml`. Surfaced when forge-workspace picks an account;
/// absent when `Agent::spawn` is called directly with
/// `display_name = None` (tests, smoke).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ForgeAccountIdentity {
    pub display_name: String,
}

impl ForgeAccountIdentity {
    /// Convenience constructor.
    pub fn new(display_name: String) -> Self {
        Self { display_name }
    }
}

/// Which backend an account talks to, declared per `[[accounts]]` in
/// `forge.toml`. This is the single source of truth for how the account
/// is probed and how its usage renders; nothing infers the backend from
/// `ANTHROPIC_BASE_URL`, which answers where the credential lives rather
/// than what the backend bills for. That key carries the account's
/// declared `base_url`: the Anthropic backend skips its usage probe when
/// one is set (a custom endpoint is not measured for the unified
/// windows, so usage reads unreported), and the gateway's auth-repair
/// class reads it beside the provider.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Provider {
    /// Anthropic proper: a setup-token credential. An account without a
    /// `base_url` probes plan windows on the default host; one carrying
    /// a `base_url` is not probed - whether its endpoint would serve the
    /// unified headers is not measured - so its usage is unreported.
    Anthropic,
    /// A `claude-code-proxy` endpoint. Base-url like OpenRouter, but its
    /// proxy serves the same windowed `/api/oauth/usage` body Anthropic
    /// does, so it bills as a subscription.
    Codex,
    /// OpenRouter: pay-per-token, probed at `{base_url}/v1/key`. No
    /// plan windows and no allowance, so its usage is spend over a
    /// period rather than a percentage.
    Openrouter,
    /// Z.ai GLM coding plan: a credit-windowed subscription probed at
    /// the monitor host derived from the base url's host root. Chat
    /// rides the same env-override shape as the other base-url
    /// providers.
    Zai,
}

impl Provider {
    /// Every accepted `provider` value, for the load error a missing or
    /// unusable declaration produces.
    pub const ACCEPTED: &'static str = "\"anthropic\", \"codex\", \"openrouter\", \"zai\"";

    /// `true` when the account authenticates with a flat `token`
    /// beside a flat `base_url`, so the loader requires the URL (a
    /// base-url provider). Both the probe and preflight's repair copy
    /// branch on this rather than on the provider itself. An Anthropic
    /// account may also carry a `base_url`; it stays a token account,
    /// so this answers what the loader requires, not whether the
    /// account has a base url.
    pub const fn uses_base_url(self) -> bool {
        matches!(self, Self::Codex | Self::Openrouter | Self::Zai)
    }
}

/// One account as the config load produces it. The gateway's account
/// state is built from these, and the spawn path stamps the per-account
/// env onto the child from here.
pub struct LoadedAccount {
    pub display_name: String,
    /// Declared backend. Drives the usage probe.
    /// See [`Provider`].
    pub provider: Provider,
    /// The flat `base_url` key. Required for a base-url provider; an
    /// Anthropic account may declare one, and without it the gateway
    /// constant is its upstream.
    pub base_url: Option<String>,
    /// The canonical model names the account serves. Drives the
    /// gateway's selection walk.
    pub models: Vec<String>,
    /// Canonical name -> upstream slug, only where the spellings
    /// differ. Keys are always members of [`Self::models`].
    pub model_slugs: std::collections::HashMap<String, String>,
    /// Canonical name -> the other names a request may arrive under for
    /// that model. Keys are always members of [`Self::models`].
    pub model_aliases: std::collections::HashMap<String, Vec<String>>,
    /// Provider-behaviour extras (timeouts, context caps, fallback
    /// switches) plus the derived credential and base-url variable
    /// stamps the gateway and the child read.
    pub env: std::collections::HashMap<String, String>,
}

/// Hand-written because the env map carries the account's credential
/// stamps, which the derived output would print.
impl std::fmt::Debug for LoadedAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let env: std::collections::BTreeMap<&str, &str> =
            self.env.keys().map(|key| (key.as_str(), "[redacted]")).collect();
        f.debug_struct("LoadedAccount")
            .field("display_name", &self.display_name)
            .field("provider", &self.provider)
            .field("base_url", &self.base_url)
            .field("models", &self.models)
            .field("model_slugs", &self.model_slugs)
            .field("model_aliases", &self.model_aliases)
            .field("env", &env)
            .finish()
    }
}

/// One OpenRouter provider-routing block, written as
/// `[models."<name>".provider]` on the model table. Every field is
/// optional and only the fields set are sent, in declaration order, so the
/// block on the wire is exactly the filter the user wrote. Unknown fields
/// are rejected so a mistyped key fails the load rather than leaving a
/// filter silently unset.
///
/// forge validates no values: OpenRouter's router is the only authority on
/// which sort strategy, provider slugs and quantizations it accepts, so a
/// value forge does not know passes through as written.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderRouting {
    /// How the surviving endpoints are ordered, using OpenRouter's own
    /// strategy names such as `price`, `throughput` or `latency`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sort: Option<String>,
    /// Provider slugs to try in this order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order: Option<Vec<String>>,
    /// Quantizations the request may be served at.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quantizations: Option<Vec<String>>,
    /// Let the router fall back to other endpoints when the preferred
    /// ones are unavailable.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub allow_fallbacks: Option<bool>,
    /// Only endpoints that support every request parameter.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub require_parameters: Option<bool>,
}

impl ProviderRouting {
    /// `true` when no field is set, so there is nothing to send.
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// How an account proves who it is, which is the only thing that
/// changes what preflight tells you to do about a failed one. Derived
/// from the provider plus the account's merged env; it carries the
/// distinction and none of the secret.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountAuth {
    /// The account authenticates with a flat `token` beside a flat
    /// `base_url` (the base-url providers), or is an Anthropic account
    /// whose env carries `ANTHROPIC_BASE_URL`. Repaired by editing the
    /// account block, which needs a restart; the 60 s usage poll
    /// recovers a transient bail.
    BaseUrl,
    /// The account's credential is a setup token, stamped onto
    /// `CLAUDE_CODE_OAUTH_TOKEN` - the only credential an Anthropic
    /// account has. Repaired by minting or re-minting the token on the
    /// account block, which needs a restart; the 60 s usage poll
    /// recovers a transient bail. An account whose block carries no
    /// token classifies here too: the repair it needs is the same.
    Token,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `ACCEPTED` is the load error's list of what the user may write,
    /// and it is hand-maintained, so a new variant can ship without
    /// appearing in it and leave the error telling people the wrong set.
    #[test]
    fn accepted_lists_every_variant() {
        for (variant, token) in [
            (Provider::Anthropic, "anthropic"),
            (Provider::Codex, "codex"),
            (Provider::Openrouter, "openrouter"),
            (Provider::Zai, "zai"),
        ] {
            let serialized =
                serde_json::to_string(&variant).expect("provider serializes to its toml token");
            assert_eq!(
                serialized,
                format!("\"{token}\""),
                "the toml spelling of {variant:?} is what a user writes",
            );
            let parsed: Provider = serde_json::from_str(&serialized)
                .unwrap_or_else(|error| panic!("{variant:?} parses from {token}: {error}"));
            assert_eq!(parsed, variant, "{variant:?} parses back from {token}");
            assert!(
                Provider::ACCEPTED.contains(token),
                "ACCEPTED must name {token}, or the load error lists the wrong set",
            );
        }
    }

    #[test]
    fn zai_rides_the_base_url_credential_shape() {
        assert!(
            Provider::Zai.uses_base_url(),
            "the credential is an ANTHROPIC_AUTH_TOKEN beside an ANTHROPIC_BASE_URL",
        );
    }

    /// The env map carries the account's credential stamps, so a
    /// `{:?}` must never print a value from it.
    #[test]
    fn a_credential_never_reaches_the_account_debug_output() {
        let account = LoadedAccount {
            display_name: "Stargate".to_owned(),
            provider: Provider::Anthropic,
            base_url: None,
            models: vec!["claude-sonnet-5".to_owned()],
            model_slugs: std::collections::HashMap::new(),
            model_aliases: std::collections::HashMap::new(),
            env: std::collections::HashMap::from([(
                "CLAUDE_CODE_OAUTH_TOKEN".to_owned(),
                "account-supersecret".to_owned(),
            )]),
        };
        let rendered = format!("{account:?}");
        assert!(
            !rendered.contains("account-supersecret"),
            "the credential stamp leaked: {rendered}",
        );
        assert!(rendered.contains("Stargate"), "the account name stays readable: {rendered}");
    }

    /// The wire object carries only what is set, in the declaration
    /// order: a golden body downstream depends on both.
    #[test]
    fn provider_routing_serializes_only_what_is_set_in_declaration_order() {
        let routing = ProviderRouting {
            sort: Some("price".to_owned()),
            order: Some(vec!["deepinfra".to_owned()]),
            quantizations: Some(vec!["fp8".to_owned()]),
            allow_fallbacks: Some(false),
            require_parameters: Some(true),
        };
        assert_eq!(
            serde_json::to_string(&routing).expect("a routing block serializes"),
            r#"{"sort":"price","order":["deepinfra"],"quantizations":["fp8"],"allow_fallbacks":false,"require_parameters":true}"#,
        );
        assert_eq!(
            serde_json::to_string(&ProviderRouting::default()).expect("an empty block serializes"),
            "{}",
            "an empty block serializes to nothing a request could carry",
        );
    }

    /// An unknown key fails the deserialize rather than arriving unset:
    /// a mistyped quantization filter would otherwise silently vanish.
    #[test]
    fn provider_routing_rejects_unknown_fields() {
        let error = serde_json::from_str::<ProviderRouting>(r#"{"quantization":["fp8"]}"#)
            .expect_err("a near-miss key is refused");
        assert!(error.to_string().contains("quantization"), "{error}");
    }
}
