//! The class catalogue and the effective-config document.
//!
//! One table lists every key the loader accepts, the area it belongs to and
//! when an edit to it takes effect; each entry also resolves its own value
//! from a `LoadedConfig`. The reload summary and the settings document both
//! read that table, so a key cannot be live in one and next-session in the
//! other.

use std::collections::BTreeSet;

use forge_agent::client::Engine;
use forge_primitives::{
    EditKind, EffectClass, SettingKind, SettingsArea, SettingsDocument, SettingsEdit, SettingsKey,
};
use serde_json::json;

use crate::config::{
    ConfigReload, DEFAULT_HANDOFF_AFTER_COMPACTIONS, DEFAULT_HANDOFF_AT_PERCENT,
    DEFAULT_MAX_THREADS_PER_PROJECT, LoadedConfig, LoadedProject, format_session_duration,
};

/// One area's fixed identity: the id the document keys on.
pub struct AreaSpec {
    pub id: &'static str,
}

/// The document's areas, in the order it carries them. `[browser]` rides with
/// the server that hosts it; `[dictate]` and `[tts]` share the voice area,
/// because they are the two directions of one conversation.
pub const AREAS: &[AreaSpec] = &[
    AreaSpec { id: "accounts" },
    AreaSpec { id: "projects" },
    AreaSpec { id: "sessions" },
    AreaSpec { id: "connectors" },
    AreaSpec { id: "server" },
    AreaSpec { id: "client" },
    AreaSpec { id: "voice" },
    AreaSpec { id: "models" },
    AreaSpec { id: "handoff" },
    AreaSpec { id: "documents" },
    AreaSpec { id: "usage" },
    AreaSpec { id: "gateway" },
    AreaSpec { id: "env" },
];

/// One row a catalogued key resolves to: a concrete path (with the instance
/// where the table repeats) and the effective value.
#[derive(Clone, PartialEq)]
struct KeyRow {
    path: String,
    kind: SettingKind,
    value: serde_json::Value,
}

fn text(path: impl Into<String>, value: impl Into<String>) -> KeyRow {
    KeyRow { path: path.into(), kind: SettingKind::String, value: json!(value.into()) }
}

/// An optional setting's raw value: the value when the file set it, and
/// `null` when it did not. A display default is not the document's statement,
/// so the client's axes path never reads one back as a setting.
fn text_set(path: impl Into<String>, value: Option<String>) -> KeyRow {
    KeyRow {
        path: path.into(),
        kind: SettingKind::String,
        value: value.map_or(serde_json::Value::Null, serde_json::Value::String),
    }
}

fn number(path: impl Into<String>, value: impl serde::Serialize) -> KeyRow {
    KeyRow { path: path.into(), kind: SettingKind::Number, value: json!(value) }
}

fn flag(path: impl Into<String>, value: bool) -> KeyRow {
    KeyRow { path: path.into(), kind: SettingKind::Bool, value: json!(value) }
}

fn list(path: impl Into<String>, values: Vec<String>) -> KeyRow {
    let value =
        serde_json::Value::Array(values.into_iter().map(serde_json::Value::String).collect());
    KeyRow { path: path.into(), kind: SettingKind::List, value }
}

/// One key's edit metadata, in the catalogue's own static form.
#[derive(Clone, Copy)]
struct EditSpec {
    kind: EditKind,
    allowed: &'static [&'static str],
    required: bool,
    group: &'static str,
    /// The key holds a credential, so its value never rides an approval ask.
    /// A property of the catalogued key, never of the path string: an env
    /// key that happens to end in `token` is not a secret.
    secret: bool,
}

const TEXT: EditSpec =
    EditSpec { kind: EditKind::String, allowed: &[], required: false, group: "", secret: false };
const NUMBER: EditSpec =
    EditSpec { kind: EditKind::Number, allowed: &[], required: false, group: "", secret: false };
const BOOLEAN: EditSpec =
    EditSpec { kind: EditKind::Bool, allowed: &[], required: false, group: "", secret: false };
const LIST: EditSpec =
    EditSpec { kind: EditKind::List, allowed: &[], required: false, group: "", secret: false };

const PERMISSION_MODES: &[&str] =
    &["default", "acceptEdits", "plan", "dontAsk", "auto", "bypassPermissions"];
/// The two engines a session can launch on. The loader parses the same
/// set in `Engine::from_stored`, and a test holds the two together.
const ENGINES: &[&str] = &["cli", "forge"];

/// The outward connectors a project may name. `None` is not a value here:
/// the key's absence is the self-contained default.
const CONNECTORS: &[&str] = &["github"];
const DICTATE_BINDS: &[&str] = &["right_cmd", "left_cmd", "off"];
const DICTATE_MODES: &[&str] = &["auto", "toggle", "hold"];
const DICTATE_STYLINGS: &[&str] = &["casual", "semi_casual", "semi_formal", "formal"];
const DICTATE_STRUCTURES: &[&str] = &["prose", "lists"];
const DICTATE_CONTEXTS: &[&str] = &["general", "email"];
const PROVIDERS: &[&str] = &["anthropic", "codex", "openrouter", "zai"];
const EFFORT_LEVELS: &[&str] = &["low", "medium", "high", "xhigh", "max"];

const fn named(spec: EditSpec, group: &'static str) -> EditSpec {
    EditSpec {
        kind: spec.kind,
        allowed: spec.allowed,
        required: spec.required,
        group,
        secret: spec.secret,
    }
}

const fn choice(allowed: &'static [&'static str]) -> EditSpec {
    EditSpec { kind: EditKind::Enum, allowed, required: false, group: "", secret: false }
}

const fn required(mut spec: EditSpec) -> EditSpec {
    spec.required = true;
    spec
}

const fn secret(mut spec: EditSpec) -> EditSpec {
    spec.secret = true;
    spec
}

/// The control and the entry a catalogued key belongs to. The default is a
/// plain text field; a numeric, boolean, list or choice key is named here, and
/// a test holds each edit kind to the value kind the resolver produces.
fn edit_spec(path: &str) -> EditSpec {
    match path {
        // accounts
        "accounts[].display_name" => named(required(TEXT), "account"),
        "accounts[].token" => named(secret(required(TEXT)), "account"),
        "accounts[].provider" => named(required(choice(PROVIDERS)), "account"),
        "accounts[].base_url" | "accounts[].model_slugs.*" | "accounts[].env.*" => {
            named(TEXT, "account")
        }
        "accounts[].models" => named(required(LIST), "account"),
        "accounts[].model_aliases.*" => named(LIST, "account"),
        // orgs
        "orgs[].name" => named(required(TEXT), "org"),
        "orgs[].accounts" => named(required(LIST), "org"),
        "orgs[].fallback_accounts" => named(LIST, "org"),
        "orgs[].browser_profile" | "orgs[].slack.workspace" => named(TEXT, "org"),
        "orgs[].engine" => named(choice(ENGINES), "org"),
        // projects
        "orgs[].projects[].name" | "orgs[].projects[].path" | "orgs[].projects[].model" => {
            named(required(TEXT), "project")
        }
        "orgs[].projects[].handoff.enabled" => named(BOOLEAN, "project"),
        "orgs[].projects[].permission_mode" => named(choice(PERMISSION_MODES), "project"),
        "orgs[].projects[].engine" => named(choice(ENGINES), "project"),
        "orgs[].projects[].connector" => named(choice(CONNECTORS), "project"),
        "orgs[].projects[].max_threads"
        | "orgs[].projects[].handoff.at_percent"
        | "orgs[].projects[].handoff.after_compactions" => named(NUMBER, "project"),
        "orgs[].projects[].env.*"
        | "orgs[].projects[].env_file"
        | "orgs[].projects[].browser_profile"
        | "orgs[].projects[].slack.workspace" => named(TEXT, "project"),
        "orgs[].projects[].document_roots" => named(LIST, "project"),
        // connectors
        "gotify.url"
        | "gotify.client_token"
        | "systemone.base_url"
        | "systemone.model"
        | "terminal.shell"
        | "vault.url"
        | "vault.email"
        | "server.bind" => required(TEXT),
        "slack[].workspace" | "slack[].token" => named(required(TEXT), "slack"),
        "slack[].app_token" => named(TEXT, "slack"),
        "slack[].poll_seconds"
        | "slack[].dm_poll_seconds"
        | "slack[].thread_idle_days"
        | "slack[].stale_after_hours" => named(NUMBER, "slack"),
        "systemone.enabled" | "server.enabled" | "dictate.enabled" | "dictate.normalizer"
        | "tts.enabled" | "handoff.enabled" | "sessions.heal" => BOOLEAN,
        "systemone.timeout_ms"
        | "server.first_frame_cap_kb"
        | "server.more_page_cap_kb"
        | "server.tool_record_cap_kb"
        | "server.conversation_memory_budget_bytes"
        | "browser.fps"
        | "browser.quality"
        | "browser.idle_minutes"
        | "terminal.scrollback_lines"
        | "terminal.idle_minutes"
        | "dictate.max_capture_minutes"
        | "dictate.chunk_tokens"
        | "tts.max_utterance_seconds"
        | "handoff.at_percent"
        | "handoff.after_compactions"
        | "vault.idle_minutes" => NUMBER,
        "server.allowed_origins" | "sessions.heal_backoff" => LIST,
        // client
        "client.mark" => choice(forge_primitives::client::MARK_NAMES),
        "client.theme" => choice(forge_primitives::client::THEME_NAMES),
        "client.font" => choice(forge_primitives::client::FONT_NAMES),
        // dictate
        "dictate.bind" => choice(DICTATE_BINDS),
        "dictate.mode" => choice(DICTATE_MODES),
        "dictate.styling" => choice(DICTATE_STYLINGS),
        "dictate.structure" => choice(DICTATE_STRUCTURES),
        "dictate.context" => choice(DICTATE_CONTEXTS),
        // models, handoff, documents, usage, gateway
        "models.*.auto_compact_window"
        | "models.*.max_output_tokens"
        | "models.*.max_context_tokens"
        | "models.*.max_thinking_tokens" => named(NUMBER, "model"),
        "models.*.effort" => named(choice(EFFORT_LEVELS), "model"),
        "models.*.disable_thinking" => named(BOOLEAN, "model"),
        "models.*.provider.quantizations" | "models.*.provider.order" => named(LIST, "model"),
        "models.*.provider.allow_fallbacks" | "models.*.provider.require_parameters" => {
            named(BOOLEAN, "model")
        }
        // `sort` is free text: forge validates no routing values, and the
        // router alone refuses a strategy it does not know.
        "models.*.provider.sort" => named(TEXT, "model"),
        "documents.max_size_mib"
        | "usage.poll_seconds"
        | "sessions.heal_attempts"
        | "server.port"
        | "gateway.port"
        | "gateway.streak_count"
        | "gateway.streak_window_secs"
        | "gateway.no_reset_cooldown_secs" => required(NUMBER),
        // the text keys and anything a later catalogue line adds
        _ => TEXT,
    }
}

fn edit_wire(spec: EditSpec) -> SettingsEdit {
    SettingsEdit {
        kind: spec.kind,
        allowed: spec.allowed.iter().map(|value| (*value).to_owned()).collect(),
        required: spec.required,
        group: (!spec.group.is_empty()).then(|| spec.group.to_owned()),
    }
}

/// One accepted key: its pattern, the area it belongs to, its class, and the
/// rows it resolves to for a load.
pub struct ConfigKey {
    pub path: &'static str,
    pub area: &'static str,
    pub class: EffectClass,
    rows: fn(&LoadedConfig) -> Vec<KeyRow>,
}

fn all_keys() -> impl Iterator<Item = &'static ConfigKey> {
    ACCOUNT_KEYS
        .iter()
        .chain(PROJECT_KEYS)
        .chain(CONNECTOR_KEYS)
        .chain(SERVER_KEYS)
        .chain(TERMINAL_KEYS)
        .chain(CLIENT_KEYS)
        .chain(DICTATE_KEYS)
        .chain(TTS_KEYS)
        .chain(MODEL_KEYS)
        .chain(SESSION_KEYS)
        .chain(HANDOFF_KEYS)
        .chain(DOCUMENT_KEYS)
        .chain(USAGE_KEYS)
        .chain(GATEWAY_KEYS)
        .chain(ENV_KEYS)
}

fn provider_label(provider: forge_primitives::account::Provider) -> &'static str {
    match provider {
        forge_primitives::account::Provider::Anthropic => "anthropic",
        forge_primitives::account::Provider::Codex => "codex",
        forge_primitives::account::Provider::Openrouter => "openrouter",
        forge_primitives::account::Provider::Zai => "zai",
    }
}

/// One leaf of a model's provider-routing table.
#[derive(Clone, Copy)]
enum ProviderLeaf {
    Sort,
    Order,
    Quantizations,
    AllowFallbacks,
    RequireParameters,
}

impl ProviderLeaf {
    fn name(self) -> &'static str {
        match self {
            Self::Sort => "sort",
            Self::Order => "order",
            Self::Quantizations => "quantizations",
            Self::AllowFallbacks => "allow_fallbacks",
            Self::RequireParameters => "require_parameters",
        }
    }
}

/// One routing-table row: the block's own value when it sets the leaf,
/// the same `not set` placeholder an unset `auto_compact_window` carries
/// otherwise.
fn provider_row(
    path: String,
    leaf: ProviderLeaf,
    block: Option<&forge_primitives::account::ProviderRouting>,
) -> KeyRow {
    match leaf {
        ProviderLeaf::Sort => match block.and_then(|block| block.sort.clone()) {
            Some(value) => text(path, value),
            None => text(path, "not set"),
        },
        ProviderLeaf::Order => match block.and_then(|block| block.order.clone()) {
            Some(values) => list(path, values),
            None => text(path, "not set"),
        },
        ProviderLeaf::Quantizations => match block.and_then(|block| block.quantizations.clone()) {
            Some(values) => list(path, values),
            None => text(path, "not set"),
        },
        ProviderLeaf::AllowFallbacks => match block.and_then(|block| block.allow_fallbacks) {
            Some(value) => flag(path, value),
            None => text(path, "not set"),
        },
        ProviderLeaf::RequireParameters => match block.and_then(|block| block.require_parameters) {
            Some(value) => flag(path, value),
            None => text(path, "not set"),
        },
    }
}

/// Every model's row for one routing leaf, keyed by its `[models]` table
/// name.
fn model_provider_rows(config: &LoadedConfig, leaf: ProviderLeaf) -> Vec<KeyRow> {
    let mut names: Vec<&String> = config.models.keys().collect();
    names.sort_unstable();
    names
        .into_iter()
        .map(|name| {
            provider_row(
                format!("models.{name}.provider.{}", leaf.name()),
                leaf,
                config.models[name].provider.as_ref(),
            )
        })
        .collect()
}

fn org_names(config: &LoadedConfig) -> Vec<&str> {
    let mut seen = BTreeSet::new();
    config.projects.iter().filter(|p| seen.insert(p.org.as_str())).map(|p| p.org.as_str()).collect()
}

fn org_project<'a>(config: &'a LoadedConfig, org: &str) -> Option<&'a LoadedProject> {
    config.projects.iter().find(|p| p.org == org)
}

fn sorted_keys<V>(map: &std::collections::HashMap<String, V>) -> Vec<&String> {
    let mut keys: Vec<&String> = map.keys().collect();
    keys.sort_unstable();
    keys
}

const ACCOUNT_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "accounts[].display_name",
        area: "accounts",
        class: EffectClass::Live,
        rows: |config| {
            config
                .accounts
                .iter()
                .map(|a| text(format!("accounts.{}.display_name", a.display_name), &a.display_name))
                .collect()
        },
    },
    ConfigKey {
        path: "accounts[].provider",
        area: "accounts",
        class: EffectClass::Live,
        rows: |config| {
            config
                .accounts
                .iter()
                .map(|a| {
                    text(
                        format!("accounts.{}.provider", a.display_name),
                        provider_label(a.provider),
                    )
                })
                .collect()
        },
    },
    ConfigKey {
        path: "accounts[].base_url",
        area: "accounts",
        class: EffectClass::Live,
        rows: |config| {
            config
                .accounts
                .iter()
                .map(|a| {
                    text(
                        format!("accounts.{}.base_url", a.display_name),
                        a.base_url.clone().unwrap_or_else(|| "not set".to_owned()),
                    )
                })
                .collect()
        },
    },
    ConfigKey {
        path: "accounts[].token",
        area: "accounts",
        class: EffectClass::Live,
        rows: |config| {
            config
                .accounts
                .iter()
                .map(|a| {
                    let variable = forge_gateway::binding::credential_variable_for(a.provider);
                    text(
                        format!("accounts.{}.token", a.display_name),
                        a.env.get(variable).cloned().unwrap_or_else(|| "not set".to_owned()),
                    )
                })
                .collect()
        },
    },
    ConfigKey {
        path: "accounts[].models",
        area: "accounts",
        class: EffectClass::Live,
        rows: |config| {
            config
                .accounts
                .iter()
                .map(|a| list(format!("accounts.{}.models", a.display_name), a.models.clone()))
                .collect()
        },
    },
    ConfigKey {
        path: "accounts[].model_slugs.*",
        area: "accounts",
        class: EffectClass::Live,
        rows: |config| {
            let mut rows = Vec::new();
            for account in &config.accounts {
                for name in sorted_keys(&account.model_slugs) {
                    rows.push(text(
                        format!("accounts.{}.model_slugs.{name}", account.display_name),
                        &account.model_slugs[name],
                    ));
                }
            }
            rows
        },
    },
    ConfigKey {
        path: "accounts[].model_aliases.*",
        area: "accounts",
        class: EffectClass::Live,
        rows: |config| {
            let mut rows = Vec::new();
            for account in &config.accounts {
                for name in sorted_keys(&account.model_aliases) {
                    rows.push(list(
                        format!("accounts.{}.model_aliases.{name}", account.display_name),
                        account.model_aliases[name].clone(),
                    ));
                }
            }
            rows
        },
    },
    ConfigKey {
        path: "accounts[].env.*",
        area: "accounts",
        class: EffectClass::NextSession,
        rows: |config| {
            let mut rows = Vec::new();
            for account in &config.accounts {
                let credential = forge_gateway::binding::credential_variable_for(account.provider);
                for name in sorted_keys(&account.env) {
                    let value = &account.env[name];
                    if name == "ANTHROPIC_BASE_URL"
                        || name == credential
                        || config.global_env.get(name) == Some(value)
                    {
                        continue;
                    }
                    rows.push(text(format!("accounts.{}.env.{name}", account.display_name), value));
                }
            }
            rows
        },
    },
];
const PROJECT_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "orgs[].name",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            org_names(config).into_iter().map(|org| text(format!("orgs.{org}.name"), org)).collect()
        },
    },
    ConfigKey {
        path: "orgs[].accounts",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            org_names(config)
                .into_iter()
                .filter_map(|org| {
                    org_project(config, org)
                        .map(|p| list(format!("orgs.{org}.accounts"), p.accounts.clone()))
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].fallback_accounts",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            org_names(config)
                .into_iter()
                .filter_map(|org| {
                    org_project(config, org).map(|p| {
                        list(format!("orgs.{org}.fallback_accounts"), p.fallback_accounts.clone())
                    })
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].browser_profile",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            org_names(config)
                .into_iter()
                .filter_map(|org| {
                    config
                        .org_browser_profiles
                        .get(org)
                        .map(|name| text(format!("orgs.{org}.browser_profile"), name))
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].engine",
        area: "projects",
        // Read when a session opens, so a save applies to the next spawn.
        class: EffectClass::NextSession,
        rows: |config| {
            org_names(config)
                .into_iter()
                .map(|org| {
                    text_set(
                        format!("orgs.{org}.engine"),
                        config.org_engines.get(org).map(|engine| engine.as_stored().to_owned()),
                    )
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].slack.workspace",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            org_names(config)
                .into_iter()
                .filter_map(|org| {
                    config
                        .org_slack
                        .get(org)
                        .map(|workspace| text(format!("orgs.{org}.slack.workspace"), workspace))
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].name",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            config.projects.iter().map(|p| text(project_path(p, "name"), &p.name)).collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].path",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            config.projects.iter().map(|p| text(project_path(p, "path"), &p.display_path)).collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].model",
        area: "projects",
        class: EffectClass::NextSession,
        rows: |config| {
            config
                .projects
                .iter()
                .map(|p| {
                    text(
                        project_path(p, "model"),
                        p.model.clone().unwrap_or_else(|| "not set".to_owned()),
                    )
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].permission_mode",
        area: "projects",
        class: EffectClass::NextSession,
        rows: |config| {
            config
                .projects
                .iter()
                .map(|p| text(project_path(p, "permission_mode"), p.permission_mode.as_wire()))
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].connector",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            config
                .projects
                .iter()
                .map(|p| {
                    text(
                        project_path(p, "connector"),
                        match p.connector {
                            Some(crate::config::ConnectorKind::Github) => "github",
                            None => "not set",
                        },
                    )
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].max_threads",
        area: "projects",
        class: EffectClass::NextSession,
        rows: |config| {
            config
                .projects
                .iter()
                .map(|p| {
                    number(
                        project_path(p, "max_threads"),
                        p.max_threads.unwrap_or(DEFAULT_MAX_THREADS_PER_PROJECT),
                    )
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].env.*",
        area: "projects",
        class: EffectClass::NextSession,
        rows: |config| {
            let mut rows = Vec::new();
            for project in &config.projects {
                for name in sorted_keys(&project.env) {
                    rows.push(text(
                        project_path(project, &format!("env.{name}")),
                        &project.env[name],
                    ));
                }
            }
            rows
        },
    },
    ConfigKey {
        path: "orgs[].projects[].env_file",
        area: "projects",
        class: EffectClass::NextSession,
        rows: |config| {
            config
                .projects
                .iter()
                .filter_map(|p| {
                    p.env_file.as_ref().map(|path| text(project_path(p, "env_file"), path))
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].document_roots",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            config
                .projects
                .iter()
                .map(|p| {
                    list(
                        project_path(p, "document_roots"),
                        p.document_roots.iter().map(|root| root.display().to_string()).collect(),
                    )
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].handoff.enabled",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            config
                .projects
                .iter()
                .filter_map(|project| {
                    let own = project.handoff?;
                    let policy = crate::config::HandoffPolicy::resolve(&config.handoff, Some(&own));
                    Some(flag(project_path(project, "handoff.enabled"), policy.enabled))
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].handoff.at_percent",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            config
                .projects
                .iter()
                .filter_map(|project| {
                    let own = project.handoff?;
                    let policy = crate::config::HandoffPolicy::resolve(&config.handoff, Some(&own));
                    Some(number(project_path(project, "handoff.at_percent"), policy.at_percent))
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].handoff.after_compactions",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            config
                .projects
                .iter()
                .filter_map(|project| {
                    let own = project.handoff?;
                    let policy = crate::config::HandoffPolicy::resolve(&config.handoff, Some(&own));
                    Some(number(
                        project_path(project, "handoff.after_compactions"),
                        policy.after_compactions,
                    ))
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].browser_profile",
        area: "projects",
        class: EffectClass::NextSession,
        rows: |config| {
            config
                .projects
                .iter()
                .map(|p| text(project_path(p, "browser_profile"), p.browser_profile.name()))
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].engine",
        area: "projects",
        // Read when a session opens, so a save applies to the next spawn.
        class: EffectClass::NextSession,
        rows: |config| {
            config
                .projects
                .iter()
                .map(|project| {
                    // The project's own key, not the resolved engine: an
                    // unset row crosses as null, so the document does not
                    // claim the org's value as the project's. The file's
                    // presence decides "already unset"; the row keeps the
                    // raw value for the answer surfaces only.
                    text_set(
                        project_path(project, "engine"),
                        project.engine.project_own().map(|engine| engine.as_stored().to_owned()),
                    )
                })
                .collect()
        },
    },
    ConfigKey {
        path: "orgs[].projects[].slack.workspace",
        area: "projects",
        class: EffectClass::Live,
        rows: |config| {
            config
                .projects
                .iter()
                .filter_map(|p| {
                    p.slack_workspace
                        .as_ref()
                        .map(|workspace| text(project_path(p, "slack.workspace"), workspace))
                })
                .collect()
        },
    },
];

fn project_path(project: &LoadedProject, key: &str) -> String {
    format!("orgs.{}.projects.{}.{key}", project.org, project.name)
}
const CONNECTOR_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "huggingface.token",
        area: "connectors",
        // Read at each install, so a save applies on the next install.
        class: EffectClass::Live,
        rows: |config| {
            vec![text(
                "huggingface.token",
                config.huggingface.token.clone().unwrap_or_else(|| "not set".to_owned()),
            )]
        },
    },
    ConfigKey {
        path: "gotify.url",
        area: "connectors",
        class: EffectClass::Restart,
        rows: |config| {
            config.gotify.as_ref().map(|g| text("gotify.url", &g.url)).into_iter().collect()
        },
    },
    ConfigKey {
        path: "gotify.client_token",
        area: "connectors",
        class: EffectClass::Restart,
        rows: |config| {
            config
                .gotify
                .as_ref()
                .map(|g| text("gotify.client_token", &g.client_token))
                .into_iter()
                .collect()
        },
    },
    ConfigKey {
        path: "slack[].workspace",
        area: "connectors",
        class: EffectClass::Restart,
        rows: |config| {
            config
                .slack
                .iter()
                .map(|s| text(format!("slack.{}.workspace", s.workspace), &s.workspace))
                .collect()
        },
    },
    ConfigKey {
        path: "slack[].token",
        area: "connectors",
        class: EffectClass::Restart,
        rows: |config| {
            config
                .slack
                .iter()
                .map(|s| text(format!("slack.{}.token", s.workspace), &s.token))
                .collect()
        },
    },
    ConfigKey {
        path: "slack[].app_token",
        area: "connectors",
        class: EffectClass::Restart,
        rows: |config| {
            config
                .slack
                .iter()
                .map(|s| text_set(format!("slack.{}.app_token", s.workspace), s.app_token.clone()))
                .collect()
        },
    },
    ConfigKey {
        path: "slack[].poll_seconds",
        area: "connectors",
        class: EffectClass::Restart,
        rows: |config| {
            config
                .slack
                .iter()
                .map(|s| number(format!("slack.{}.poll_seconds", s.workspace), s.poll_seconds))
                .collect()
        },
    },
    ConfigKey {
        path: "slack[].dm_poll_seconds",
        area: "connectors",
        class: EffectClass::Restart,
        rows: |config| {
            config
                .slack
                .iter()
                .map(|s| {
                    number(format!("slack.{}.dm_poll_seconds", s.workspace), s.dm_poll_seconds)
                })
                .collect()
        },
    },
    ConfigKey {
        path: "slack[].thread_idle_days",
        area: "connectors",
        class: EffectClass::Live,
        rows: |config| {
            config
                .slack
                .iter()
                .map(|s| {
                    number(format!("slack.{}.thread_idle_days", s.workspace), s.thread_idle_days)
                })
                .collect()
        },
    },
    ConfigKey {
        path: "slack[].stale_after_hours",
        area: "connectors",
        class: EffectClass::Live,
        rows: |config| {
            config
                .slack
                .iter()
                .map(|s| {
                    number(format!("slack.{}.stale_after_hours", s.workspace), s.stale_after_hours)
                })
                .collect()
        },
    },
    ConfigKey {
        path: "systemone.enabled",
        area: "connectors",
        class: EffectClass::NextSession,
        rows: |config| {
            config.systemone.as_ref().map(|_| flag("systemone.enabled", true)).into_iter().collect()
        },
    },
    ConfigKey {
        path: "systemone.base_url",
        area: "connectors",
        class: EffectClass::NextSession,
        rows: |config| {
            config
                .systemone
                .as_ref()
                .map(|s| text("systemone.base_url", &s.base_url))
                .into_iter()
                .collect()
        },
    },
    ConfigKey {
        path: "systemone.api_key",
        area: "connectors",
        class: EffectClass::NextSession,
        rows: |config| {
            config
                .systemone
                .as_ref()
                .map(|s| {
                    text("systemone.api_key", s.api_key.clone().unwrap_or_else(|| "not set".into()))
                })
                .into_iter()
                .collect()
        },
    },
    ConfigKey {
        path: "systemone.model",
        area: "connectors",
        class: EffectClass::NextSession,
        rows: |config| {
            config
                .systemone
                .as_ref()
                .map(|s| text("systemone.model", &s.model))
                .into_iter()
                .collect()
        },
    },
    ConfigKey {
        path: "systemone.timeout_ms",
        area: "connectors",
        class: EffectClass::NextSession,
        rows: |config| {
            config
                .systemone
                .as_ref()
                .map(|s| number("systemone.timeout_ms", s.timeout_ms))
                .into_iter()
                .collect()
        },
    },
    ConfigKey {
        path: "vault.url",
        area: "connectors",
        class: EffectClass::Live,
        rows: |config| {
            vec![text_set("vault.url", config.vault.as_ref().map(|vault| vault.url.clone()))]
        },
    },
    ConfigKey {
        path: "vault.email",
        area: "connectors",
        class: EffectClass::Live,
        rows: |config| {
            vec![text_set("vault.email", config.vault.as_ref().map(|vault| vault.email.clone()))]
        },
    },
    ConfigKey {
        path: "vault.idle_minutes",
        area: "connectors",
        class: EffectClass::Live,
        rows: |config| {
            vec![number(
                "vault.idle_minutes",
                config.vault.as_ref().and_then(|vault| vault.idle_minutes),
            )]
        },
    },
];

const SERVER_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "server.enabled",
        area: "server",
        class: EffectClass::Restart,
        rows: |config| vec![flag("server.enabled", config.server.enabled)],
    },
    ConfigKey {
        path: "server.port",
        area: "server",
        class: EffectClass::Restart,
        rows: |config| vec![number("server.port", config.server.port)],
    },
    ConfigKey {
        path: "server.bind",
        area: "server",
        class: EffectClass::Restart,
        rows: |config| vec![text("server.bind", config.server.bind.to_string())],
    },
    ConfigKey {
        path: "server.allowed_origins",
        area: "server",
        class: EffectClass::Live,
        rows: |config| vec![list("server.allowed_origins", config.server.allowed_origins.clone())],
    },
    ConfigKey {
        path: "server.first_frame_cap_kb",
        area: "server",
        class: EffectClass::Live,
        rows: |config| vec![number("server.first_frame_cap_kb", config.server.first_frame_cap_kb)],
    },
    ConfigKey {
        path: "server.more_page_cap_kb",
        area: "server",
        class: EffectClass::Live,
        rows: |config| vec![number("server.more_page_cap_kb", config.server.more_page_cap_kb)],
    },
    ConfigKey {
        path: "server.tool_record_cap_kb",
        area: "server",
        class: EffectClass::Live,
        rows: |config| vec![number("server.tool_record_cap_kb", config.server.tool_record_cap_kb)],
    },
    ConfigKey {
        path: "server.conversation_memory_budget_bytes",
        area: "server",
        class: EffectClass::Restart,
        rows: |config| {
            vec![number(
                "server.conversation_memory_budget_bytes",
                config.server.conversation_memory_budget_bytes,
            )]
        },
    },
    ConfigKey {
        path: "server.startup_gate",
        area: "server",
        class: EffectClass::Restart,
        rows: |config| vec![text_set("server.startup_gate", config.server.startup_gate.clone())],
    },
    ConfigKey {
        path: "browser.fps",
        area: "server",
        class: EffectClass::NextSession,
        rows: |config| vec![number("browser.fps", config.browser.fps)],
    },
    ConfigKey {
        path: "browser.quality",
        area: "server",
        class: EffectClass::NextSession,
        rows: |config| vec![number("browser.quality", config.browser.quality)],
    },
    ConfigKey {
        path: "browser.idle_minutes",
        area: "server",
        class: EffectClass::Live,
        rows: |config| vec![number("browser.idle_minutes", config.browser.idle_minutes)],
    },
];

const TERMINAL_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "terminal.shell",
        area: "server",
        class: EffectClass::NextSession,
        rows: |config| vec![text("terminal.shell", &config.terminal.shell)],
    },
    ConfigKey {
        path: "terminal.scrollback_lines",
        area: "server",
        class: EffectClass::NextSession,
        rows: |config| vec![number("terminal.scrollback_lines", config.terminal.scrollback_lines)],
    },
    ConfigKey {
        path: "terminal.idle_minutes",
        area: "server",
        class: EffectClass::Live,
        rows: |config| vec![number("terminal.idle_minutes", config.terminal.idle_minutes)],
    },
];

fn enum_name<T: serde::Serialize>(value: T) -> String {
    serde_json::to_value(value).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default()
}

const CLIENT_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "client.mark",
        area: "client",
        class: EffectClass::Live,
        rows: |config| vec![text_set("client.mark", config.client.mark.clone())],
    },
    ConfigKey {
        path: "client.theme",
        area: "client",
        class: EffectClass::Live,
        rows: |config| vec![text_set("client.theme", config.client.theme.clone())],
    },
    ConfigKey {
        path: "client.font",
        area: "client",
        class: EffectClass::Live,
        rows: |config| vec![text_set("client.font", config.client.font.clone())],
    },
];

const DICTATE_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "dictate.enabled",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| vec![flag("dictate.enabled", config.dictate.enabled)],
    },
    ConfigKey {
        path: "dictate.models_dir",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| {
            vec![text(
                "dictate.models_dir",
                config.dictate.models_dir.clone().unwrap_or_else(|| "not set".to_owned()),
            )]
        },
    },
    ConfigKey {
        path: "dictate.transcribe_model",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| {
            vec![text(
                "dictate.transcribe_model",
                config.dictate.transcribe_model.clone().unwrap_or_else(|| "not set".to_owned()),
            )]
        },
    },
    ConfigKey {
        path: "dictate.cleanup_model",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| {
            vec![text(
                "dictate.cleanup_model",
                config.dictate.cleanup_model.clone().unwrap_or_else(|| "not set".to_owned()),
            )]
        },
    },
    ConfigKey {
        path: "dictate.language",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| {
            vec![text(
                "dictate.language",
                config.dictate.language.clone().unwrap_or_else(|| "autodetect".to_owned()),
            )]
        },
    },
    ConfigKey {
        path: "dictate.normalizer",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| vec![flag("dictate.normalizer", config.dictate.normalizer)],
    },
    ConfigKey {
        path: "dictate.max_capture_minutes",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| {
            vec![number("dictate.max_capture_minutes", config.dictate.max_capture_minutes)]
        },
    },
    ConfigKey {
        path: "dictate.chunk_tokens",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| {
            vec![number(
                "dictate.chunk_tokens",
                config.dictate.chunk_tokens.unwrap_or(
                    u64::try_from(forge_dictate::normalize::CHUNK_TOKENS).unwrap_or(u64::MAX),
                ),
            )]
        },
    },
    ConfigKey {
        path: "dictate.bind",
        area: "voice",
        class: EffectClass::Live,
        rows: |config| vec![text("dictate.bind", config.dictate.bind.label())],
    },
    ConfigKey {
        path: "dictate.mode",
        area: "voice",
        class: EffectClass::Live,
        rows: |config| vec![text("dictate.mode", config.dictate.mode.label())],
    },
    ConfigKey {
        path: "dictate.styling",
        area: "voice",
        class: EffectClass::NextSession,
        rows: |config| {
            vec![text(
                "dictate.styling",
                config.dictate.styling.map_or_else(
                    || enum_name(forge_dictate::normalize::Styling::default()),
                    enum_name,
                ),
            )]
        },
    },
    ConfigKey {
        path: "dictate.structure",
        area: "voice",
        class: EffectClass::NextSession,
        rows: |config| {
            vec![text(
                "dictate.structure",
                config.dictate.structure.map_or_else(
                    || enum_name(forge_dictate::normalize::Structure::default()),
                    enum_name,
                ),
            )]
        },
    },
    ConfigKey {
        path: "dictate.context",
        area: "voice",
        class: EffectClass::NextSession,
        rows: |config| {
            vec![text(
                "dictate.context",
                config.dictate.context.map_or_else(
                    || enum_name(forge_dictate::normalize::Context::default()),
                    enum_name,
                ),
            )]
        },
    },
];

/// The speaking role's keys: the other direction of the same voice area.
const TTS_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "tts.enabled",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| vec![flag("tts.enabled", config.tts.enabled)],
    },
    ConfigKey {
        path: "tts.models_dir",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| {
            vec![text(
                "tts.models_dir",
                config.tts.models_dir.clone().unwrap_or_else(|| "not set".to_owned()),
            )]
        },
    },
    ConfigKey {
        path: "tts.speaking_model",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| {
            vec![text(
                "tts.speaking_model",
                config
                    .tts
                    .speaking_model
                    .clone()
                    .unwrap_or_else(|| crate::tts::SPEAKING_MODEL.to_owned()),
            )]
        },
    },
    ConfigKey {
        path: "tts.voice",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| {
            vec![text(
                "tts.voice",
                config.tts.voice.clone().unwrap_or_else(|| forge_tts::DEFAULT_VOICE.to_owned()),
            )]
        },
    },
    ConfigKey {
        path: "tts.max_utterance_seconds",
        area: "voice",
        class: EffectClass::Restart,
        rows: |config| vec![number("tts.max_utterance_seconds", config.tts.max_utterance_seconds)],
    },
];

const MODEL_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "models.*.auto_compact_window",
        area: "models",
        class: EffectClass::NextSession,
        rows: |config| {
            let mut names: Vec<&String> = config.models.keys().collect();
            names.sort_unstable();
            names
                .into_iter()
                .map(|name| {
                    let path = format!("models.{name}.auto_compact_window");
                    match config.models[name].auto_compact_window {
                        Some(window) => number(path, window),
                        None => text(path, "not set"),
                    }
                })
                .collect()
        },
    },
    ConfigKey {
        path: "models.*.max_output_tokens",
        area: "models",
        class: EffectClass::NextSession,
        rows: |config| {
            let mut names: Vec<&String> = config.models.keys().collect();
            names.sort_unstable();
            names
                .into_iter()
                .map(|name| {
                    let path = format!("models.{name}.max_output_tokens");
                    match config.models[name].max_output_tokens {
                        Some(value) => number(path, value),
                        None => text(path, "not set"),
                    }
                })
                .collect()
        },
    },
    ConfigKey {
        path: "models.*.max_context_tokens",
        area: "models",
        class: EffectClass::NextSession,
        rows: |config| {
            let mut names: Vec<&String> = config.models.keys().collect();
            names.sort_unstable();
            names
                .into_iter()
                .map(|name| {
                    let path = format!("models.{name}.max_context_tokens");
                    match config.models[name].max_context_tokens {
                        Some(value) => number(path, value),
                        None => text(path, "not set"),
                    }
                })
                .collect()
        },
    },
    ConfigKey {
        path: "models.*.effort",
        area: "models",
        class: EffectClass::NextSession,
        rows: |config| {
            let mut names: Vec<&String> = config.models.keys().collect();
            names.sort_unstable();
            names
                .into_iter()
                .map(|name| {
                    let path = format!("models.{name}.effort");
                    match config.models[name].effort.as_deref() {
                        Some(effort) => text(path, effort),
                        None => text(path, "not set"),
                    }
                })
                .collect()
        },
    },
    ConfigKey {
        path: "models.*.max_thinking_tokens",
        area: "models",
        class: EffectClass::NextSession,
        rows: |config| {
            let mut names: Vec<&String> = config.models.keys().collect();
            names.sort_unstable();
            names
                .into_iter()
                .map(|name| {
                    let path = format!("models.{name}.max_thinking_tokens");
                    match config.models[name].max_thinking_tokens {
                        Some(value) => number(path, value),
                        None => text(path, "not set"),
                    }
                })
                .collect()
        },
    },
    ConfigKey {
        path: "models.*.disable_thinking",
        area: "models",
        class: EffectClass::NextSession,
        rows: |config| {
            let mut names: Vec<&String> = config.models.keys().collect();
            names.sort_unstable();
            names
                .into_iter()
                .map(|name| {
                    let path = format!("models.{name}.disable_thinking");
                    match config.models[name].disable_thinking {
                        Some(value) => flag(path, value),
                        None => text(path, "not set"),
                    }
                })
                .collect()
        },
    },
    ConfigKey {
        path: "models.*.provider.sort",
        area: "models",
        class: EffectClass::Live,
        rows: |config| model_provider_rows(config, ProviderLeaf::Sort),
    },
    ConfigKey {
        path: "models.*.provider.order",
        area: "models",
        class: EffectClass::Live,
        rows: |config| model_provider_rows(config, ProviderLeaf::Order),
    },
    ConfigKey {
        path: "models.*.provider.quantizations",
        area: "models",
        class: EffectClass::Live,
        rows: |config| model_provider_rows(config, ProviderLeaf::Quantizations),
    },
    ConfigKey {
        path: "models.*.provider.allow_fallbacks",
        area: "models",
        class: EffectClass::Live,
        rows: |config| model_provider_rows(config, ProviderLeaf::AllowFallbacks),
    },
    ConfigKey {
        path: "models.*.provider.require_parameters",
        area: "models",
        class: EffectClass::Live,
        rows: |config| model_provider_rows(config, ProviderLeaf::RequireParameters),
    },
];

const SESSION_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "sessions.heal",
        area: "sessions",
        class: EffectClass::Live,
        rows: |config| vec![flag("sessions.heal", config.sessions.heal)],
    },
    ConfigKey {
        path: "sessions.heal_attempts",
        area: "sessions",
        class: EffectClass::Live,
        rows: |config| vec![number("sessions.heal_attempts", config.sessions.heal_attempts)],
    },
    ConfigKey {
        path: "sessions.heal_backoff",
        area: "sessions",
        class: EffectClass::Live,
        rows: |config| {
            vec![list(
                "sessions.heal_backoff",
                config.sessions.heal_backoff.iter().copied().map(format_session_duration).collect(),
            )]
        },
    },
    ConfigKey {
        path: "sessions.heal_stable",
        area: "sessions",
        class: EffectClass::Live,
        rows: |config| {
            vec![text("sessions.heal_stable", format_session_duration(config.sessions.heal_stable))]
        },
    },
];

const HANDOFF_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "handoff.enabled",
        area: "handoff",
        class: EffectClass::Live,
        rows: |config| vec![flag("handoff.enabled", config.handoff.enabled.unwrap_or(true))],
    },
    ConfigKey {
        path: "handoff.at_percent",
        area: "handoff",
        class: EffectClass::Live,
        rows: |config| {
            vec![number(
                "handoff.at_percent",
                config.handoff.at_percent.unwrap_or(u32::from(DEFAULT_HANDOFF_AT_PERCENT)),
            )]
        },
    },
    ConfigKey {
        path: "handoff.after_compactions",
        area: "handoff",
        class: EffectClass::Live,
        rows: |config| {
            vec![number(
                "handoff.after_compactions",
                config.handoff.after_compactions.unwrap_or(DEFAULT_HANDOFF_AFTER_COMPACTIONS),
            )]
        },
    },
];

const DOCUMENT_KEYS: &[ConfigKey] = &[ConfigKey {
    path: "documents.max_size_mib",
    area: "documents",
    class: EffectClass::Live,
    rows: |config| {
        vec![number("documents.max_size_mib", config.document_max_bytes / (1024 * 1024))]
    },
}];

const USAGE_KEYS: &[ConfigKey] = &[ConfigKey {
    path: "usage.poll_seconds",
    area: "usage",
    class: EffectClass::Live,
    rows: |config| vec![number("usage.poll_seconds", config.usage_poll_interval.as_secs())],
}];

const GATEWAY_KEYS: &[ConfigKey] = &[
    ConfigKey {
        path: "gateway.port",
        area: "gateway",
        class: EffectClass::Restart,
        rows: |config| vec![number("gateway.port", config.gateway_port)],
    },
    ConfigKey {
        path: "gateway.streak_count",
        area: "gateway",
        class: EffectClass::Live,
        rows: |config| vec![number("gateway.streak_count", config.gateway_rotation.streak_count)],
    },
    ConfigKey {
        path: "gateway.streak_window_secs",
        area: "gateway",
        class: EffectClass::Live,
        rows: |config| {
            vec![number(
                "gateway.streak_window_secs",
                config.gateway_rotation.streak_window.as_secs(),
            )]
        },
    },
    ConfigKey {
        path: "gateway.no_reset_cooldown_secs",
        area: "gateway",
        class: EffectClass::Live,
        rows: |config| {
            vec![number(
                "gateway.no_reset_cooldown_secs",
                config.gateway_rotation.no_reset_cooldown.as_secs(),
            )]
        },
    },
];

const ENV_KEYS: &[ConfigKey] = &[ConfigKey {
    path: "env.*",
    area: "env",
    class: EffectClass::NextSession,
    rows: |config| {
        sorted_keys(&config.global_env)
            .into_iter()
            .map(|name| text(format!("env.{name}"), &config.global_env[name]))
            .collect()
    },
}];

/// The instance names and the key's own name for one row.
///
/// A name can contain dots - an account display name, an org, a project, a
/// model slug, an env var - so the split cannot be done on separators
/// alone. The config's own instance names say where a name ends, and the
/// catalogue's table segments say where a repeated key's own name begins.
fn split_row(area: &str, path: &str, config: &LoadedConfig) -> (Vec<String>, String) {
    match area {
        "accounts" => {
            if let Some((account, tail)) =
                instance(path, "accounts.", config.accounts.iter().map(|a| a.display_name.as_str()))
            {
                return (
                    vec![account.to_owned()],
                    key_leaf(tail, &["model_slugs", "model_aliases", "env"]),
                );
            }
        }
        "projects" => {
            let best = config
                .projects
                .iter()
                .filter_map(|project| {
                    let prefix = format!("orgs.{}.projects.{}.", project.org, project.name);
                    path.strip_prefix(&prefix).map(|tail| (project, tail))
                })
                .max_by_key(|(project, _)| project.org.len() + project.name.len());
            if let Some((project, tail)) = best {
                return (
                    vec![project.org.clone(), project.name.clone()],
                    key_leaf(tail, &["env", "handoff", "slack"]),
                );
            }
            // The org's own rows (`orgs[].name`, `accounts`, `fallback_accounts`,
            // `browser_profile`, `slack.workspace`) carry no project segment;
            // they group by the org so two orgs do not interleave.
            if let Some((org, tail)) =
                instance(path, "orgs.", config.projects.iter().map(|p| p.org.as_str()))
            {
                return (vec![org.to_owned()], key_leaf(tail, &["slack"]));
            }
        }
        "connectors" => {
            if let Some((workspace, tail)) =
                instance(path, "slack.", config.slack.iter().map(|s| s.workspace.as_str()))
            {
                return (vec!["slack".to_owned(), workspace.to_owned()], tail.to_owned());
            }
            if let Some((table, tail)) = path.split_once('.') {
                return (vec![table.to_owned()], tail.to_owned());
            }
        }
        "models" => {
            if let Some((name, tail)) =
                instance(path, "models.", config.models.keys().map(String::as_str))
            {
                return (vec![name.to_owned()], key_leaf(tail, &["provider"]));
            }
        }
        // The two directions of one conversation, each in its own box: the
        // table a key belongs to is its group, as it is for `[server]`.
        "server" | "voice" => {
            if let Some((table, tail)) = path.split_once('.') {
                return (vec![table.to_owned()], tail.to_owned());
            }
        }
        "env" => {
            if let Some(rest) = path.strip_prefix("env.") {
                return (Vec::new(), rest.to_owned());
            }
        }
        _ => {}
    }
    (Vec::new(), last_segment(path))
}

/// The longest of `names` the path names after `prefix`, and the key tail
/// that follows it.
///
/// The longest match is what keeps a name that is a prefix of another
/// (`Beta` beside `Beta.Two`) on its own rows. The corner it cannot
/// resolve is a name that itself ends in a key-looking segment: with `a`
/// beside `a.env`, the row `accounts.a.env.FLAG` matches the longer name
/// and is grouped under `a.env`. Telling those apart needs the catalogue's
/// key set, which a row path does not carry.
fn instance<'a, 'b>(
    path: &'b str,
    prefix: &str,
    names: impl Iterator<Item = &'a str>,
) -> Option<(&'a str, &'b str)> {
    let rest = path.strip_prefix(prefix)?;
    names
        .filter_map(|name| {
            rest.strip_prefix(name).and_then(|tail| tail.strip_prefix('.').map(|tail| (name, tail)))
        })
        .max_by_key(|(name, _)| name.len())
}

/// The key's own name from a tail that may start with a repeated table:
/// `model_slugs.glm-5.3-flash` names the slug, not the table.
fn key_leaf(tail: &str, tables: &[&str]) -> String {
    for table in tables {
        if let Some(rest) = tail.strip_prefix(table).and_then(|rest| rest.strip_prefix('.')) {
            return rest.to_owned();
        }
    }
    last_segment(tail)
}

fn last_segment(path: &str) -> String {
    path.rsplit('.').next().unwrap_or(path).to_owned()
}

/// The whole document for one load, every catalogued key resolved.
pub(crate) fn document(config: &LoadedConfig) -> SettingsDocument {
    let areas = AREAS
        .iter()
        .map(|area| SettingsArea {
            id: area.id.to_owned(),
            keys: all_keys()
                .filter(|key| key.area == area.id)
                .flat_map(|key| {
                    (key.rows)(config).into_iter().map(|row| {
                        let (group, leaf) = split_row(area.id, &row.path, config);
                        SettingsKey {
                            path: row.path,
                            leaf,
                            group,
                            pattern: key.path.to_owned(),
                            kind: row.kind,
                            value: row.value,
                            class: key.class,
                            edit: edit_wire(edit_spec(key.path)),
                        }
                    })
                })
                .collect(),
        })
        .collect();
    SettingsDocument { fingerprint: config.raw_fingerprint.clone(), areas }
}

/// One key a settings tool can address: the document row the writer would
/// locate, with everything an edit needs to be built and validated.
pub(crate) struct SettingsTarget {
    pub path: String,
    pub pattern: String,
    pub area: String,
    pub class: EffectClass,
    pub edit: SettingsEdit,
    pub current: serde_json::Value,
    /// The catalogue says this key holds a credential, so a write's approval
    /// ask carries a placeholder rather than the value.
    pub secret: bool,
}

/// The document row a concrete path names, or `None` when the path is no
/// key this load resolves. `settings__get` and `settings__set` take a path
/// exactly as the row states it - never a catalogue pattern, which has no
/// value and no instance to write.
pub(crate) fn target(document: &SettingsDocument, path: &str) -> Option<SettingsTarget> {
    for area in &document.areas {
        if let Some(key) = area.keys.iter().find(|key| key.path == path) {
            return Some(SettingsTarget {
                path: key.path.clone(),
                pattern: key.pattern.clone(),
                area: area.id.clone(),
                class: key.class,
                edit: key.edit.clone(),
                current: key.value.clone(),
                secret: edit_spec(&key.pattern).secret,
            });
        }
    }
    None
}

/// One catalogue pattern's own metadata, for a key the config does not set
/// and therefore emits no row for.
pub(crate) struct CatalogueKeyTarget {
    pub class: EffectClass,
    pub edit: SettingsEdit,
}

/// The catalogue entry a pattern names, or `None` when it is not a key the
/// loader accepts.
pub(crate) fn catalogue_target(pattern: &str) -> Option<CatalogueKeyTarget> {
    all_keys()
        .find(|key| key.path == pattern)
        .map(|key| CatalogueKeyTarget { class: key.class, edit: edit_wire(edit_spec(key.path)) })
}

/// The row a writer locates for a key the document does not carry: its
/// pattern and path are the edit's own, and only the fields `set_key` reads
/// are populated.
pub(crate) fn synthetic_key(path: &str, pattern: &str) -> Option<SettingsKey> {
    let catalogue = catalogue_target(pattern)?;
    Some(SettingsKey {
        path: path.to_owned(),
        leaf: crate::settings_write::leaf_of(pattern, path)
            .unwrap_or_else(|| path.rsplit('.').next().unwrap_or(path).to_owned()),
        group: Vec::new(),
        pattern: pattern.to_owned(),
        // `set_key` validates and locates from `edit`, `pattern` and `path`;
        // these describe a document row it does not have.
        kind: SettingKind::String,
        value: serde_json::Value::Null,
        class: catalogue.class,
        edit: catalogue.edit,
    })
}

/// The target a caller's path names for a read or a write.
///
/// A configured key is the document's own row. **A catalogue key the config
/// does not set emits no row at all** - an optional `browser_profile`, an
/// `env_file`, a handoff policy - so the path is matched back to its
/// catalogue pattern here: the key is addressable with `current` null, and
/// the writer creates it on the write. The instances a pattern takes must
/// still exist, so a mistyped account, org, project or workspace resolves to
/// nothing rather than to a key nothing owns. `new_accounts` names the
/// accounts a write is creating: an account the config does not declare yet
/// resolves only when the same batch declares it.
pub(crate) fn resolve_target(
    config: &LoadedConfig,
    document: &SettingsDocument,
    path: &str,
    new_accounts: &[String],
) -> Option<SettingsTarget> {
    if let Some(row) = target(document, path) {
        return Some(row);
    }
    let mut best: Option<(usize, SettingsTarget)> = None;
    for key in all_keys() {
        let Some(names) = crate::settings_write::match_pattern(key.path, path) else { continue };
        if !instances_exist(config, key.path, &names, new_accounts) {
            continue;
        }
        // A dotted instance name can let a broader pattern match the same
        // path; the pattern with more literal segments is the specific one.
        let literals = key
            .path
            .split('.')
            .filter(|segment| *segment != "*" && !segment.ends_with("[]"))
            .count();
        let found = SettingsTarget {
            path: path.to_owned(),
            pattern: key.path.to_owned(),
            area: key.area.to_owned(),
            class: key.class,
            edit: edit_wire(edit_spec(key.path)),
            current: serde_json::Value::Null,
            secret: edit_spec(key.path).secret,
        };
        if best.as_ref().is_none_or(|(best_literals, _)| literals > *best_literals) {
            best = Some((literals, found));
        }
    }
    best.map(|(_, found)| found)
}

/// Whether the instance names a pattern took all exist in `config`, or are
/// declared for creation by the same batch.
fn instances_exist(
    config: &LoadedConfig,
    pattern: &str,
    names: &[String],
    new_accounts: &[String],
) -> bool {
    if pattern.starts_with("orgs[].projects[].") {
        let (Some(org), Some(project)) = (names.first(), names.get(1)) else { return false };
        return config.projects.iter().any(|held| &held.org == org && &held.name == project);
    }
    if pattern.starts_with("orgs[].") {
        let Some(org) = names.first() else { return false };
        return config.projects.iter().any(|held| &held.org == org);
    }
    if pattern.starts_with("accounts[].") {
        let Some(account) = names.first() else { return false };
        return new_accounts.iter().any(|name| name == account)
            || config.accounts.iter().any(|held| &held.display_name == account);
    }
    if pattern.starts_with("slack[].") {
        let Some(workspace) = names.first() else { return false };
        return config.slack.iter().any(|held| &held.workspace == workspace);
    }
    // `models.*` and the global tables have no entry list to check against:
    // setting a model's key creates its table, which the loader accepts.
    true
}

/// The account names a concrete path can be read as, one per catalogue
/// account pattern it fills. The catalogue's own matcher takes each name, so
/// a name containing dots resolves the way the writer's does. A path like
/// `accounts.X.env.token` is ambiguous on its own - the token pattern reads
/// the name as `X.env` - so the caller picks the name the config declares or
/// the batch creates.
pub(crate) fn account_names(path: &str) -> Vec<String> {
    ACCOUNT_KEYS
        .iter()
        .filter_map(|key| crate::settings_write::match_pattern(key.path, path))
        .filter_map(|names| names.first().cloned())
        .collect()
}

/// The project a concrete path belongs to, when the path is one of a
/// project's keys. The config's own names are matched, longest first, so a
/// project name containing a dot stays one name.
///
/// Org-level keys are [`owning_org`]'s, and global keys belong to neither.
pub(crate) fn owning_project<'a>(
    config: &'a LoadedConfig,
    path: &str,
) -> Option<&'a LoadedProject> {
    config
        .projects
        .iter()
        .filter(|project| {
            path.starts_with(&format!("orgs.{}.projects.{}.", project.org, project.name))
        })
        .max_by_key(|project| project.org.len() + project.name.len())
}

/// The engine a `settings__get` answer states at `path`, when the path is
/// an engine key: the resolved engine for its scope, so an unset org or
/// project answers the built-in `forge` instead of a null the reader would
/// have to resolve from the precedence rules itself.
///
/// The document's own row keeps the raw value - `null` for a key the file
/// does not set - for the answer surfaces only; the file's presence is what
/// decides "already unset".
pub(crate) fn resolved_engine_at(config: &LoadedConfig, path: &str) -> Option<Engine> {
    if let Some(project) = owning_project(config, path) {
        return (path == project_path(project, "engine")).then_some(project.engine.engine);
    }
    let org = owning_org(config, path)?;
    (path == format!("orgs.{org}.engine"))
        .then(|| config.org_engines.get(org).copied().unwrap_or_default())
}

/// The org a concrete path belongs to, when it is one of the org's own keys
/// (`orgs.<org>.browser_profile`, the org's Slack binding) rather than a
/// project's. A read from another org is refused by name like another
/// project's key is: the org's settings shape every project in it, and the
/// org segment is ownership even though the plan's sentence names projects.
pub(crate) fn owning_org<'a>(config: &'a LoadedConfig, path: &str) -> Option<&'a str> {
    org_names(config)
        .into_iter()
        .filter(|org| path.starts_with(&format!("orgs.{org}.")))
        .max_by_key(|org| org.len())
        .filter(|org| {
            let rest = &path[format!("orgs.{org}.").len()..];
            !rest.starts_with("projects.")
        })
}

/// The name of a value's edit control, as the document carries it.
fn edit_kind_name(kind: forge_primitives::EditKind) -> &'static str {
    match kind {
        forge_primitives::EditKind::String => "string",
        forge_primitives::EditKind::Number => "number",
        forge_primitives::EditKind::Bool => "bool",
        forge_primitives::EditKind::Enum => "enum",
        forge_primitives::EditKind::List => "list",
    }
}

/// The instance names a repeated catalogue key takes, for the caller's own
/// reach: its project's keys list its project alone, and the global
/// accounts, workspaces and models list every one this config declares.
fn index_instances(config: &LoadedConfig, pattern: &str, org: &str, project: &str) -> Vec<String> {
    if pattern.starts_with("accounts[]") {
        return config.accounts.iter().map(|account| account.display_name.clone()).collect();
    }
    if pattern.starts_with("orgs[].projects[]") {
        return config
            .projects
            .iter()
            .filter(|held| held.org == org && held.name == project)
            .map(|held| format!("{}/{}", held.org, held.name))
            .collect();
    }
    if pattern.starts_with("orgs[]") {
        if config.projects.iter().any(|held| held.org == org) {
            return vec![org.to_owned()];
        }
        return Vec::new();
    }
    if pattern.starts_with("slack[]") {
        return config.slack.iter().map(|workspace| workspace.workspace.clone()).collect();
    }
    if pattern.starts_with("models.*") {
        let mut names: Vec<String> = config.models.keys().cloned().collect();
        names.sort_unstable();
        return names;
    }
    Vec::new()
}

/// Whether `forge.toml` itself names a document row.
///
/// The document's rows carry resolved values - a loader default, a value
/// inherited from the org, the resolvers' `not set` placeholder - so
/// presence cannot be read off them. This walks the file the config was
/// loaded from: one parse per build, with the row's catalogue pattern
/// naming its shape. `settings__index`'s state and `settings__get`'s `set`
/// are the same answer, from this one predicate over one snapshot.
pub(crate) struct FilePresence<'a> {
    config: &'a LoadedConfig,
    file: toml::Value,
}

impl<'a> FilePresence<'a> {
    pub(crate) fn new(config: &'a LoadedConfig) -> Self {
        let file = toml::from_str(&config.raw_toml)
            .unwrap_or_else(|_| toml::Value::Table(toml::map::Map::new()));
        Self { config, file }
    }

    /// Whether the file names the row at `path`, a concrete instance of the
    /// catalogue key `pattern`.
    pub(crate) fn row_is_set(&self, pattern: &str, path: &str) -> bool {
        self.locate(pattern, path).is_some()
    }

    /// The file's own value at a row, when it names the key. Read where a
    /// catalogue key has no document row of its own - a global env key the
    /// loader consumes, say - so a `set: true` answer can still carry the
    /// value rather than a null.
    pub(crate) fn row_value(&self, pattern: &str, path: &str) -> Option<serde_json::Value> {
        self.locate(pattern, path).and_then(|value| serde_json::to_value(value).ok())
    }

    /// Whether the file names any key under a table whose document rows can
    /// omit a file-named key: the loader drops the gateway keys from every
    /// env layer, so a table holding only those names no row and the index
    /// would read unset where `settings__get` answers set. The layers are
    /// the loader's own list, so one added there reaches the match below
    /// rather than reading unset.
    pub(crate) fn any_under(&self, pattern: &str) -> bool {
        use crate::config::{GATEWAY_KEY_ENV_LAYERS, GatewayEnvLayer};

        fn has_keys(value: Option<&toml::Value>) -> bool {
            value.and_then(toml::Value::as_table).is_some_and(|table| !table.is_empty())
        }
        let Some(layer) = GATEWAY_KEY_ENV_LAYERS
            .iter()
            .copied()
            .find(|layer| pattern.strip_suffix(".*") == Some(layer_catalogue_pattern(*layer)))
        else {
            return false;
        };
        match layer {
            GatewayEnvLayer::Global => has_keys(self.file.get("env")),
            GatewayEnvLayer::Account => self
                .file
                .get("accounts")
                .and_then(toml::Value::as_array)
                .is_some_and(|entries| entries.iter().any(|entry| has_keys(entry.get("env")))),
        }
    }

    fn locate(&self, pattern: &str, path: &str) -> Option<&toml::Value> {
        // The repeated tables are arrays of entries named by a field, and a
        // name may contain dots, so the instance is found against the
        // config's own names rather than by cutting the path.
        if pattern.starts_with("orgs[].projects[].") {
            let (project, tail) = self
                .config
                .projects
                .iter()
                .filter_map(|project| {
                    let prefix = format!("orgs.{}.projects.{}.", project.org, project.name);
                    path.strip_prefix(&prefix).map(|tail| (project, tail))
                })
                .max_by_key(|(project, _)| project.org.len() + project.name.len())?;
            let org = named_entry(self.array("orgs")?, "name", &project.org)?;
            let project_entry =
                named_entry(org.get("projects")?.as_array()?, "name", &project.name)?;
            return walk_tail(project_entry, tail);
        }
        if pattern.starts_with("orgs[].") {
            let org = self
                .config
                .projects
                .iter()
                .map(|project| project.org.as_str())
                .filter(|org| path.starts_with(&format!("orgs.{org}.")))
                .max_by_key(|org| org.len())?;
            let rest = path.strip_prefix(&format!("orgs.{org}."))?;
            return walk_tail(named_entry(self.array("orgs")?, "name", org)?, rest);
        }
        if pattern.starts_with("accounts[].") {
            let (account, tail) = self
                .config
                .accounts
                .iter()
                .filter_map(|account| {
                    let prefix = format!("accounts.{}.", account.display_name);
                    path.strip_prefix(&prefix).map(|tail| (account, tail))
                })
                .max_by_key(|(account, _)| account.display_name.len())?;
            let entry =
                named_entry(self.array("accounts")?, "display_name", &account.display_name)?;
            return walk_tail(entry, tail);
        }
        if pattern.starts_with("slack[].") {
            let (workspace, tail) = self
                .config
                .slack
                .iter()
                .filter_map(|slack| {
                    let prefix = format!("slack.{}.", slack.workspace);
                    path.strip_prefix(&prefix).map(|tail| (slack, tail))
                })
                .max_by_key(|(slack, _)| slack.workspace.len())?;
            let entry = named_entry(self.array("slack")?, "workspace", &workspace.workspace)?;
            return walk_tail(entry, tail);
        }
        if pattern.starts_with("models.*.") {
            let (name, tail) = self
                .config
                .models
                .keys()
                .filter_map(|name| {
                    path.strip_prefix(&format!("models.{name}.")).map(|tail| (name, tail))
                })
                .max_by_key(|(name, _)| name.len())?;
            return walk_tail(self.file.get("models")?.get(name.as_str())?, tail);
        }
        if pattern == "env.*" {
            return self.file.get("env")?.get(path.strip_prefix("env.")?);
        }
        // A fixed-name key: the path is its own location in the file.
        let mut node = &self.file;
        for segment in path.split('.') {
            node = node.get(segment)?;
        }
        Some(node)
    }

    fn array(&self, table: &str) -> Option<&Vec<toml::Value>> {
        self.file.get(table)?.as_array()
    }
}

fn named_entry<'a>(entries: &'a [toml::Value], field: &str, name: &str) -> Option<&'a toml::Value> {
    entries.iter().find(|entry| entry.get(field).and_then(toml::Value::as_str) == Some(name))
}

/// The key's own dotted location inside one instance's table. Env variables
/// and model slugs are map keys and are taken whole, because their names may
/// contain dots.
fn walk_tail<'a>(entry: &'a toml::Value, tail: &str) -> Option<&'a toml::Value> {
    for table in ["env", "model_slugs", "model_aliases"] {
        if let Some(rest) = tail.strip_prefix(&format!("{table}.")) {
            return entry.get(table)?.get(rest);
        }
    }
    let mut node = entry;
    for segment in tail.split('.') {
        node = node.get(segment)?;
    }
    Some(node)
}

/// The catalogue pattern an env layer's keys live under, without the `.*`
/// the presence question carries.
fn layer_catalogue_pattern(layer: crate::config::GatewayEnvLayer) -> &'static str {
    use crate::config::GatewayEnvLayer;
    match layer {
        GatewayEnvLayer::Global => "env",
        GatewayEnvLayer::Account => "accounts[].env",
    }
}

/// Whether a row is one the caller's reach covers: its own project's rows
/// and its own org's, so another project's set key does not mark the
/// caller's index as set.
fn index_row_in_reach(row: &SettingsKey, pattern: &str, org: &str, project: &str) -> bool {
    if pattern.starts_with("orgs[].projects[]") {
        row.group.first().is_some_and(|held| held == org)
            && row.group.get(1).is_some_and(|held| held == project)
    } else if pattern.starts_with("orgs[]") {
        row.group.first().is_some_and(|held| held == org)
    } else {
        true
    }
}

/// The compact catalogue an agent reads: sections and keys with type, whether
/// the config sets one, and when an edit lands. No value crosses, so this is
/// the shape of the file without its contents.
pub(crate) fn index_text(
    config: &LoadedConfig,
    document: &SettingsDocument,
    org: &str,
    project: &str,
) -> String {
    use std::fmt::Write as _;

    let rows: Vec<&SettingsKey> = document.areas.iter().flat_map(|area| &area.keys).collect();
    let presence = FilePresence::new(config);
    let mut out = String::from(
        "forge's configuration, one line per catalogue key:\n\
         key  type  state  effect  [instances]\n\
         `unset` means forge.toml does not name the key; settings__get answers its effective \
         value, so a key with a built-in still reads one.\n",
    );
    let _ = writeln!(out, "your project: {org}/{project}");
    for area in AREAS {
        out.push('\n');
        out.push_str(area.id);
        out.push('\n');
        for key in all_keys().filter(|key| key.area == area.id) {
            // The env layers can hold a file-named key the document has no
            // row for (the loader drops the gateway keys), so those patterns
            // also ask the file itself; every other pattern's rows are
            // complete.
            let set = presence.any_under(key.path)
                || rows.iter().any(|row| {
                    row.pattern == key.path
                        && index_row_in_reach(row, key.path, org, project)
                        && presence.row_is_set(key.path, &row.path)
                });
            let instances = index_instances(config, key.path, org, project);
            let pattern = key.path;
            let _ = write!(
                out,
                "  {}  {}  {}  {}",
                pattern,
                edit_kind_name(edit_spec(pattern).kind),
                if set { "set" } else { "unset" },
                key.class.as_str(),
            );
            if !instances.is_empty() {
                let _ = write!(out, "  [{}]", instances.join(", "));
            }
            out.push('\n');
        }
    }
    out
}

/// The reload summary, derived from the same rows the settings document
/// carries: a key reported as moved and the class `settings__index` prints are
/// one table's.
pub(crate) fn diff(previous: &LoadedConfig, next: &LoadedConfig) -> ConfigReload {
    let mut reload = ConfigReload::default();
    for key in all_keys() {
        let old = (key.rows)(previous);
        let new = (key.rows)(next);
        for path in changed_paths(&old, &new) {
            match key.class {
                EffectClass::Restart => reload.restart_only.push(path),
                EffectClass::Live | EffectClass::NextSession => reload.changed.push(path),
            }
        }
    }
    reload
}

fn changed_paths(old: &[KeyRow], new: &[KeyRow]) -> Vec<String> {
    let old_by_path: std::collections::HashMap<&str, &KeyRow> =
        old.iter().map(|row| (row.path.as_str(), row)).collect();
    let new_by_path: std::collections::HashMap<&str, &KeyRow> =
        new.iter().map(|row| (row.path.as_str(), row)).collect();
    let mut changed = Vec::new();
    for row in new {
        if old_by_path.get(row.path.as_str()) != Some(&row) {
            changed.push(row.path.clone());
        }
    }
    for row in old {
        if !new_by_path.contains_key(row.path.as_str()) {
            changed.push(row.path.clone());
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config setting every key the loader accepts, so the catalogue can
    /// be walked against the loader itself rather than against a list that
    /// moves with it. A key added to a struct without a row here is what the
    /// completeness test below is for.
    const EVERY_KEY: &str = r#"
[env]
GLOBAL_FLAG = "1"

[[accounts]]
display_name = "Primary"
provider = "openrouter"
base_url = "https://openrouter.ai/api"
token = "sk-settings-index-sentinel"
models = ["glm-5.3-flash"]
model_slugs = { "glm-5.3-flash" = "z-ai/glm-5.3-flash" }
model_aliases = { "glm-5.3-flash" = ["glm-flash"] }

[accounts.env]
PROVIDER_FLAG = "1"

[[orgs]]
name = "TestOrg"
accounts = ["Primary"]
fallback_accounts = ["Primary"]
browser_profile = "work"
engine = "forge"

[orgs.slack]
workspace = "Test Slack"

[[orgs.projects]]
name = "proj"
path = "/tmp/proj"
model = "glm-5.3-flash"
permission_mode = "auto"
connector = "github"
max_threads = 3
env_file = "/tmp/forge-settings-test.env"
document_roots = ["/tmp"]
browser_profile = "projprofile"
engine = "cli"

[orgs.projects.env]
PROJECT_FLAG = "1"

[orgs.projects.handoff]
enabled = false
at_percent = 70
after_compactions = 2

[orgs.projects.slack]
workspace = "Test Slack"

[models."glm-5.3-flash"]
auto_compact_window = 1024
max_output_tokens = 32000
max_context_tokens = 200000
effort = "high"
max_thinking_tokens = 16000
disable_thinking = false

[models."glm-5.3-flash".provider]
sort = "price"
order = ["deepinfra", "together"]
quantizations = ["fp8"]
allow_fallbacks = false
require_parameters = true

[handoff]
enabled = true
at_percent = 80
after_compactions = 3

[dictate]
enabled = true
models_dir = "/tmp/models"
transcribe_model = "m1"
cleanup_model = "m2"
language = "en"
normalizer = false
max_capture_minutes = 10
chunk_tokens = 512
bind = "left_cmd"
mode = "hold"
styling = "casual"
structure = "lists"
context = "email"

[tts]
enabled = true
models_dir = "/tmp/tts-models"
speaking_model = "hexgrad/Kokoro-82M"
voice = "af_heart"
max_utterance_seconds = 60

[huggingface]
token = "hf_test"

[gotify]
url = "https://gotify.test"
client_token = "g"

[systemone]
enabled = true
base_url = "https://systemone.test"
api_key = "k"
model = "jev"
timeout_ms = 1000

[vault]
url = "https://vault.test"
email = "vault@example.com"
idle_minutes = 30

[[slack]]
workspace = "Test Slack"
token = "x"
app_token = "xapp-x"
poll_seconds = 10
dm_poll_seconds = 60
thread_idle_days = 3
stale_after_hours = 6

[gateway]
port = 8787
streak_count = 3
streak_window_secs = 30
no_reset_cooldown_secs = 20

[server]
enabled = true
port = 8790
bind = "127.0.0.1"
startup_gate = "/opt/forge/gate.sh"
first_frame_cap_kb = 64
more_page_cap_kb = 64
tool_record_cap_kb = 8
conversation_memory_budget_bytes = 2147483648
allowed_origins = ["http://localhost:8080"]

[client]
mark = "panes"
theme = "dark"
font = "system"

[browser]
fps = 10
quality = 50
idle_minutes = 5

[terminal]
shell = "/bin/zsh"
scrollback_lines = 1000
idle_minutes = 15

[documents]
max_size_mib = 5

[usage]
poll_seconds = 5

[sessions]
heal = false
heal_attempts = 2
heal_backoff = ["1s", "2s"]
heal_stable = "1m"
"#;

    /// Two orgs, one with dotted names, for the org-level rows and the
    /// dotted instances the split must keep whole.
    const TWO_ORGS: &str = r#"
[[accounts]]
display_name = "Acme.Corp"
provider = "anthropic"
token = "t"
models = ["claude-sonnet-5"]

[[orgs]]
name = "Acme.Corp"
accounts = ["Acme.Corp"]

[orgs.slack]
workspace = "Acme Workspace"

[[orgs.projects]]
name = "api.v2"
path = "/tmp/api"

[orgs.projects.slack]
workspace = "Acme Workspace"

[[orgs]]
name = "Beta"
accounts = ["Acme.Corp"]

[[orgs.projects]]
name = "web"
path = "/tmp/web"

[[slack]]
workspace = "Acme Workspace"
token = "x"
poll_seconds = 10
dm_poll_seconds = 60
thread_idle_days = 3
stale_after_hours = 6
"#;

    fn load(raw: &str) -> LoadedConfig {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge dir");
        std::fs::write(forge.join("forge.toml"), raw).expect("write config");
        crate::config::load_from_dir(dir.path()).expect("the fixture loads")
    }

    /// The load refusal a probe config produces, without the tempdir naming
    /// anything the test reads back.
    fn load_error(raw: &str) -> crate::error::WorkspaceError {
        let dir = tempfile::tempdir().expect("tempdir");
        let forge = dir.path().join("forge");
        std::fs::create_dir_all(&forge).expect("forge dir");
        std::fs::write(forge.join("forge.toml"), raw).expect("write config");
        crate::config::load_from_dir(dir.path()).expect_err("the stray key is refused")
    }

    /// Every key the loader accepts, as the fixture's own leaf paths, is in
    /// the catalogue, and every catalogue entry is a key the fixture sets.
    /// A key accepted by a struct but missing here is the drift this catches
    /// only if the fixture moves with the struct; the round trip is what
    /// proves each catalogued path is really accepted.
    #[test]
    fn the_catalogue_is_the_loaders_key_set() {
        let value: toml::Value = toml::from_str(EVERY_KEY).expect("the fixture parses");
        let mut leaves = Vec::new();
        collect_leaves("", &value, &mut leaves);
        let fixture: BTreeSet<String> = leaves.iter().map(|path| normalize_path(path)).collect();
        let catalogue: BTreeSet<String> = all_keys().map(|key| key.path.to_owned()).collect();
        assert_eq!(
            fixture, catalogue,
            "a key the fixture sets has no catalogue row, or the catalogue names a key the \
             loader does not accept",
        );
    }

    /// The other direction, from the structs themselves: a stray key makes
    /// serde name every field it would accept, so a field added to a struct
    /// reaches this test without anyone remembering to add it to a list.
    #[test]
    fn the_catalogue_covers_every_field_the_loader_accepts() {
        const BASE: &str = r#"
[[orgs]]
name = "O"
accounts = ["A"]

[[orgs.projects]]
name = "P"
path = "/tmp/p"

[[accounts]]
display_name = "A"
provider = "anthropic"
token = "t"
models = ["m"]
"#;
        let top = accepted_fields(&format!("zzz_unknown = 1\n{BASE}"));
        let accounts = accepted_fields(&format!(
            "{BASE}\n[[accounts]]\nzzz_unknown = 1\ndisplay_name = \"B\"\nprovider = \
             \"anthropic\"\ntoken = \"t\"\nmodels = [\"m\"]\n"
        ));
        let orgs = accepted_fields(&format!(
            "{BASE}\n[[orgs]]\nzzz_unknown = 1\nname = \"O2\"\naccounts = [\"A\"]\n"
        ));
        let projects = accepted_fields(&format!(
            "{BASE}\n[[orgs]]\nname = \"O2\"\naccounts = [\"A\"]\n[[orgs.projects]]\n\
             zzz_unknown = 1\nname = \"P2\"\npath = \"/tmp/p2\"\n"
        ));
        let org_slack = accepted_fields(&format!(
            "{BASE}\n[[orgs]]\nname = \"O2\"\naccounts = [\"A\"]\n[orgs.slack]\nzzz_unknown = 1\n"
        ));
        let project_slack = accepted_fields(&format!(
            "{BASE}\n[[orgs]]\nname = \"O2\"\naccounts = [\"A\"]\n[[orgs.projects]]\nname = \
             \"P2\"\npath = \"/tmp/p2\"\n[orgs.projects.slack]\nzzz_unknown = 1\n"
        ));
        let project_handoff = accepted_fields(&format!(
            "{BASE}\n[[orgs]]\nname = \"O2\"\naccounts = [\"A\"]\n[[orgs.projects]]\nname = \
             \"P2\"\npath = \"/tmp/p2\"\n[orgs.projects.handoff]\nzzz_unknown = 1\n"
        ));
        let models = accepted_fields(&format!("{BASE}\n[models.\"m\"]\nzzz_unknown = 1\n"));
        // The routing table is nested inside a model, so its own probe names
        // the fields it accepts.
        let model_provider_routing =
            accepted_fields(&format!("{BASE}\n[models.\"m\".provider]\nzzz_unknown = 1\n"));
        let handoff = accepted_fields(&format!("{BASE}\n[handoff]\nzzz_unknown = 1\n"));
        let dictate = accepted_fields(&format!("{BASE}\n[dictate]\nzzz_unknown = 1\n"));
        let tts = accepted_fields(&format!("{BASE}\n[tts]\nzzz_unknown = 1\n"));
        let huggingface = accepted_fields(&format!("{BASE}\n[huggingface]\nzzz_unknown = 1\n"));
        let gotify = accepted_fields(&format!("{BASE}\n[gotify]\nzzz_unknown = 1\n"));
        let systemone = accepted_fields(&format!("{BASE}\n[systemone]\nzzz_unknown = 1\n"));
        let vault = accepted_fields(&format!("{BASE}\n[vault]\nzzz_unknown = 1\n"));
        let slack = accepted_fields(&format!("{BASE}\n[[slack]]\nzzz_unknown = 1\n"));
        let gateway = accepted_fields(&format!("{BASE}\n[gateway]\nzzz_unknown = 1\n"));
        let server = accepted_fields(&format!("{BASE}\n[server]\nzzz_unknown = 1\n"));
        let client = accepted_fields(&format!("{BASE}\n[client]\nzzz_unknown = 1\n"));
        let browser = accepted_fields(&format!("{BASE}\n[browser]\nzzz_unknown = 1\n"));
        let terminal = accepted_fields(&format!("{BASE}\n[terminal]\nzzz_unknown = 1\n"));
        let documents = accepted_fields(&format!("{BASE}\n[documents]\nzzz_unknown = 1\n"));
        let usage = accepted_fields(&format!("{BASE}\n[usage]\nzzz_unknown = 1\n"));
        let sessions = accepted_fields(&format!("{BASE}\n[sessions]\nzzz_unknown = 1\n"));

        assert_eq!(
            models.iter().map(String::as_str).collect::<Vec<_>>(),
            [
                "auto_compact_window",
                "disable_thinking",
                "effort",
                "max_context_tokens",
                "max_output_tokens",
                "max_thinking_tokens",
                "provider",
            ],
            "the model table's fields moved",
        );

        let mut accepted = BTreeSet::new();
        for field in &top {
            match field.as_str() {
                // The retired sections a stale file may still carry.
                "web" | "workers" | "projects" | "selection" | "ui" => {}
                "orgs" => accepted.extend(org_names_from(&orgs, &projects, &org_slack, &handoff)),
                "accounts" => accepted.extend(account_names_from(&accounts)),
                "models" => {
                    accepted.insert("models.*.auto_compact_window".to_owned());
                    accepted.insert("models.*.max_output_tokens".to_owned());
                    accepted.insert("models.*.max_context_tokens".to_owned());
                    accepted.insert("models.*.effort".to_owned());
                    accepted.insert("models.*.max_thinking_tokens".to_owned());
                    accepted.insert("models.*.disable_thinking".to_owned());
                    accepted.extend(provider_routing_names(
                        &model_provider_routing,
                        "models.*.provider.",
                    ));
                }
                "handoff" => accepted.extend(handoff_names(&handoff, "handoff.")),
                "dictate" => {
                    accepted.extend(dictate.iter().map(|field| format!("dictate.{field}")));
                }
                "tts" => accepted.extend(tts.iter().map(|field| format!("tts.{field}"))),
                "huggingface" => {
                    accepted.extend(huggingface.iter().map(|field| format!("huggingface.{field}")));
                }
                "gotify" => accepted.extend(gotify.iter().map(|field| format!("gotify.{field}"))),
                "systemone" => {
                    accepted.extend(systemone.iter().map(|field| format!("systemone.{field}")));
                }
                "vault" => accepted.extend(vault.iter().map(|field| format!("vault.{field}"))),
                "slack" => accepted.extend(slack_names(&slack)),
                "gateway" => {
                    accepted.extend(gateway.iter().map(|field| format!("gateway.{field}")));
                }
                "server" => accepted.extend(server.iter().map(|field| format!("server.{field}"))),
                "client" => accepted.extend(client.iter().map(|field| format!("client.{field}"))),
                "browser" => {
                    accepted.extend(browser.iter().map(|field| format!("browser.{field}")));
                }
                "terminal" => {
                    accepted.extend(terminal.iter().map(|field| format!("terminal.{field}")));
                }
                "documents" => {
                    accepted.extend(documents.iter().map(|field| format!("documents.{field}")));
                }
                "usage" => accepted.extend(usage.iter().map(|field| format!("usage.{field}"))),
                "sessions" => {
                    accepted.extend(sessions.iter().map(|field| format!("sessions.{field}")));
                }
                "env" => {
                    accepted.insert("env.*".to_owned());
                }
                other => panic!("no catalogue rule for the top-level field `{other}`"),
            }
        }
        // The retired `max_workers` spelling is a serde field only so the
        // loader can refuse it with its replacement named; it is not a
        // settable key and has no catalogue row.
        accepted.remove("orgs[].projects[].max_workers");
        let catalogue: BTreeSet<String> = all_keys().map(|key| key.path.to_owned()).collect();
        assert_eq!(
            accepted, catalogue,
            "a field the loader accepts has no catalogue row, or the catalogue names a key the \
             loader does not accept",
        );
        // The project probes are read through the org expansion above; this
        // names them so a later edit cannot drop those two probes silently.
        assert!(!project_slack.is_empty(), "the project slack probe named no fields");
        assert!(!project_handoff.is_empty(), "the project handoff probe named no fields");
    }

    fn accepted_fields(probe: &str) -> BTreeSet<String> {
        let error = load_error(probe);
        let message = error.to_string();
        let listed = message
            .split("expected ")
            .nth(1)
            .unwrap_or_else(|| panic!("serde named no accepted fields: {message}"));
        let listed = listed.strip_prefix("one of ").unwrap_or(listed);
        listed
            .split(", ")
            .flat_map(|field| field.split(" or "))
            .map(|field| field.trim().trim_matches('`').to_owned())
            .filter(|field| field != "zzz_unknown")
            .collect()
    }

    fn org_names_from(
        orgs: &BTreeSet<String>,
        projects: &BTreeSet<String>,
        org_slack: &BTreeSet<String>,
        handoff: &BTreeSet<String>,
    ) -> Vec<String> {
        let mut names = Vec::new();
        for field in orgs {
            match field.as_str() {
                "slack" => {
                    names.extend(org_slack.iter().map(|field| format!("orgs[].slack.{field}")));
                }
                "projects" => names.extend(project_names(projects, org_slack, handoff)),
                other => names.push(format!("orgs[].{other}")),
            }
        }
        names
    }

    /// A project's fields, with its own nested tables expanded by the
    /// probes taken at `[orgs.projects.slack]` and
    /// `[orgs.projects.handoff]`.
    fn project_names(
        projects: &BTreeSet<String>,
        project_slack: &BTreeSet<String>,
        handoff: &BTreeSet<String>,
    ) -> Vec<String> {
        let mut names = Vec::new();
        for field in projects {
            match field.as_str() {
                "env" => names.push("orgs[].projects[].env.*".to_owned()),
                "slack" => names.extend(
                    project_slack.iter().map(|field| format!("orgs[].projects[].slack.{field}")),
                ),
                "handoff" => names.extend(handoff_names(handoff, "orgs[].projects[].handoff.")),
                other => names.push(format!("orgs[].projects[].{other}")),
            }
        }
        names
    }

    fn account_names_from(accounts: &BTreeSet<String>) -> Vec<String> {
        accounts
            .iter()
            .map(|field| match field.as_str() {
                "env" | "model_slugs" | "model_aliases" => format!("accounts[].{field}.*"),
                other => format!("accounts[].{other}"),
            })
            .collect()
    }

    /// One routing table's catalogue leaves, prefixed into its concrete key
    /// paths.
    fn provider_routing_names(block: &BTreeSet<String>, prefix: &str) -> Vec<String> {
        block.iter().map(|field| format!("{prefix}{field}")).collect()
    }

    fn handoff_names(handoff: &BTreeSet<String>, prefix: &str) -> Vec<String> {
        handoff.iter().map(|field| format!("{prefix}{field}")).collect()
    }

    fn slack_names(slack: &BTreeSet<String>) -> Vec<String> {
        slack.iter().map(|field| format!("slack[].{field}")).collect()
    }

    /// **The socket's origin list edits as a list.** It is the one list key
    /// whose control the default text fallback would describe wrong.
    #[test]
    fn the_allowed_origins_edit_is_a_list() {
        assert_eq!(edit_spec("server.allowed_origins").kind, EditKind::List);
    }

    /// Every catalogued key names an area the document carries, so no key is
    /// silently dropped from it.
    #[test]
    fn every_key_names_a_carried_area() {
        let areas: std::collections::BTreeSet<&str> = AREAS.iter().map(|area| area.id).collect();
        for key in all_keys() {
            assert!(areas.contains(key.area), "{} names no carried area", key.path);
        }
    }

    /// **A dotted name stays whole.** A model slug, an env flag, a display
    /// name or a project can contain dots, so neither a row's leaf nor its
    /// group may be cut at the last one.
    #[test]
    fn a_dotted_name_keeps_its_leaf_and_group() {
        let config = load(EVERY_KEY);
        let document = document(&config);
        let check = |area: &str, path: &str, leaf: &str, group: &[&str]| {
            let carried = document
                .areas
                .iter()
                .find(|candidate| candidate.id == area)
                .and_then(|area| area.keys.iter().find(|key| key.path == path))
                .unwrap_or_else(|| panic!("{path} names no carried area"));
            assert_eq!(carried.leaf, leaf, "{path} leaf");
            let expected: Vec<String> = group.iter().map(|part| (*part).to_owned()).collect();
            assert_eq!(carried.group, expected, "{path} group");
        };
        check(
            "accounts",
            "accounts.Primary.model_slugs.glm-5.3-flash",
            "glm-5.3-flash",
            &["Primary"],
        );
        check("accounts", "accounts.Primary.env.PROVIDER_FLAG", "PROVIDER_FLAG", &["Primary"]);
        check(
            "projects",
            "orgs.TestOrg.projects.proj.handoff.enabled",
            "enabled",
            &["TestOrg", "proj"],
        );
        check(
            "models",
            "models.glm-5.3-flash.auto_compact_window",
            "auto_compact_window",
            &["glm-5.3-flash"],
        );
        check("connectors", "slack.Test Slack.token", "token", &["slack", "Test Slack"]);
        check("server", "browser.fps", "fps", &["browser"]);
        check("usage", "usage.poll_seconds", "poll_seconds", &[]);
        check(
            "models",
            "models.glm-5.3-flash.provider.quantizations",
            "quantizations",
            &["glm-5.3-flash"],
        );
        check(
            "models",
            "models.glm-5.3-flash.provider.require_parameters",
            "require_parameters",
            &["glm-5.3-flash"],
        );
    }

    /// **The model provider table is one addressable surface with five
    /// keys.** The index lists every pattern, `settings__get` resolves a
    /// concrete path to the block's own value and edit control, and a
    /// changed block is reported live - the forward leg reads it on its
    /// next request.
    #[test]
    fn the_model_provider_catalogue_carries_the_five_keys() {
        let config = load(EVERY_KEY);
        let document = document(&config);
        let text = index_text(&config, &document, "TestOrg", "proj");
        for pattern in [
            "models.*.provider.sort",
            "models.*.provider.order",
            "models.*.provider.quantizations",
            "models.*.provider.allow_fallbacks",
            "models.*.provider.require_parameters",
        ] {
            assert!(
                text.lines().any(|line| line.trim_start().starts_with(&format!("{pattern}  "))),
                "{pattern} is missing from the index: {text}",
            );
        }

        // Every one of the five rows carries the value the fixture sets,
        // the edit kind that value's shape implies, and the live class a
        // forward's next request reads it under.
        let quantizations = target(&document, "models.glm-5.3-flash.provider.quantizations")
            .expect("the quantizations row");
        assert_eq!(quantizations.pattern, "models.*.provider.quantizations");
        assert_eq!(quantizations.current, json!(["fp8"]));
        assert_eq!(quantizations.edit.kind, EditKind::List);
        assert_eq!(
            quantizations.class,
            EffectClass::Live,
            "a forward reads it on its next request",
        );

        let sort = target(&document, "models.glm-5.3-flash.provider.sort").expect("sort row");
        assert_eq!(sort.current, json!("price"));
        assert_eq!(
            sort.edit.kind,
            EditKind::String,
            "sort is free text; the router owns its values"
        );
        assert_eq!(sort.edit.allowed, Vec::<String>::new());
        assert_eq!(sort.class, EffectClass::Live);

        let order = target(&document, "models.glm-5.3-flash.provider.order").expect("order row");
        assert_eq!(order.current, json!(["deepinfra", "together"]));
        assert_eq!(
            order.edit.kind,
            EditKind::List,
            "order is a list of provider slugs, as free of forge values as sort",
        );
        assert_eq!(order.edit.allowed, Vec::<String>::new());
        assert_eq!(order.class, EffectClass::Live);

        let fallbacks = target(&document, "models.glm-5.3-flash.provider.allow_fallbacks")
            .expect("the fallback row");
        assert_eq!(fallbacks.current, json!(false));
        assert_eq!(fallbacks.edit.kind, EditKind::Bool);
        assert_eq!(fallbacks.class, EffectClass::Live);

        let require = target(&document, "models.glm-5.3-flash.provider.require_parameters")
            .expect("the require_parameters row");
        assert_eq!(require.current, json!(true));
        assert_eq!(require.edit.kind, EditKind::Bool);
        assert_eq!(require.class, EffectClass::Live);

        // A changed block is a live reload, never a next-session one: the
        // gateway's forward reads the published map.
        let changed = EVERY_KEY.replace("allow_fallbacks = false", "allow_fallbacks = true");
        let reload = diff(&config, &load(&changed));
        let path = "models.glm-5.3-flash.provider.allow_fallbacks";
        assert!(reload.changed.iter().any(|changed| changed == path), "{path} is live: {reload:?}");
        assert!(
            !reload.restart_only.iter().any(|path| path.contains(".provider.")),
            "provider routing needs no restart: {reload:?}",
        );
    }

    /// **The [models] spawn parameters are one addressable surface with
    /// five keys beside auto_compact_window.** The index lists every
    /// pattern, settings__get resolves a concrete path to the table's own
    /// value and edit control, and a changed value is reported next-session.
    #[test]
    fn the_model_parameter_catalogue_carries_the_five_keys() {
        let config = load(EVERY_KEY);
        let document = document(&config);
        let text = index_text(&config, &document, "TestOrg", "proj");
        for pattern in [
            "models.*.max_output_tokens",
            "models.*.max_context_tokens",
            "models.*.effort",
            "models.*.max_thinking_tokens",
            "models.*.disable_thinking",
        ] {
            assert!(
                text.lines().any(|line| line.trim_start().starts_with(&format!("{pattern}  "))),
                "{pattern} is missing from the index: {text}",
            );
        }

        let output = target(&document, "models.glm-5.3-flash.max_output_tokens")
            .expect("the max_output_tokens row");
        assert_eq!(output.pattern, "models.*.max_output_tokens");
        assert_eq!(output.current, json!(32000));
        assert_eq!(output.edit.kind, EditKind::Number);
        assert_eq!(output.edit.group, Some("model".to_owned()));
        assert_eq!(output.class, EffectClass::NextSession);

        let context = target(&document, "models.glm-5.3-flash.max_context_tokens")
            .expect("the max_context_tokens row");
        assert_eq!(context.pattern, "models.*.max_context_tokens");
        assert_eq!(context.current, json!(200_000));
        assert_eq!(context.edit.kind, EditKind::Number);
        assert_eq!(context.edit.group, Some("model".to_owned()));
        assert_eq!(context.class, EffectClass::NextSession);

        let effort = target(&document, "models.glm-5.3-flash.effort").expect("effort row");
        assert_eq!(effort.pattern, "models.*.effort");
        assert_eq!(effort.current, json!("high"));
        assert_eq!(effort.edit.kind, EditKind::Enum);
        assert_eq!(
            effort.edit.allowed,
            vec![
                "low".to_owned(),
                "medium".to_owned(),
                "high".to_owned(),
                "xhigh".to_owned(),
                "max".to_owned(),
            ],
        );
        assert_eq!(effort.edit.group, Some("model".to_owned()));
        assert_eq!(effort.class, EffectClass::NextSession);

        let thinking = target(&document, "models.glm-5.3-flash.max_thinking_tokens")
            .expect("max_thinking_tokens row");
        assert_eq!(thinking.pattern, "models.*.max_thinking_tokens");
        assert_eq!(thinking.current, json!(16000));
        assert_eq!(thinking.edit.kind, EditKind::Number);
        assert_eq!(thinking.edit.group, Some("model".to_owned()));
        assert_eq!(thinking.class, EffectClass::NextSession);

        let disable = target(&document, "models.glm-5.3-flash.disable_thinking")
            .expect("disable_thinking row");
        assert_eq!(disable.pattern, "models.*.disable_thinking");
        assert_eq!(disable.current, json!(false));
        assert_eq!(disable.edit.kind, EditKind::Bool);
        assert_eq!(disable.edit.group, Some("model".to_owned()));
        assert_eq!(disable.class, EffectClass::NextSession);

        // An empty model table yields rows for the model with every key
        // carrying the `not set` placeholder; the index reads unset.
        let unset_config = load(TWO_PROJECTS);
        let unset_document = super::document(&unset_config);
        for path in [
            "models.claude-sonnet-5.max_output_tokens",
            "models.claude-sonnet-5.max_context_tokens",
            "models.claude-sonnet-5.effort",
            "models.claude-sonnet-5.max_thinking_tokens",
            "models.claude-sonnet-5.disable_thinking",
        ] {
            assert_eq!(
                target(&unset_document, path).expect("row").current,
                json!("not set"),
                "{path} carries the not-set placeholder",
            );
        }
        let unset_text = index_text(&unset_config, &unset_document, "Acme", "one");
        let line = unset_text
            .lines()
            .find(|line| line.trim_start().starts_with("models.*.max_output_tokens  "))
            .expect("the pattern is listed");
        assert!(line.contains("unset"), "the unset placeholder is not a setting: {line}");
    }

    /// **Two orgs keep their own headers.** The org's own rows carry no
    /// project segment, so without an org match they would fall into one
    /// unlabelled group and interleave.
    #[test]
    fn an_org_level_row_keeps_its_org_group() {
        let config = load(TWO_ORGS);
        let document = document(&config);
        let projects = document
            .areas
            .iter()
            .find(|area| area.id == "projects")
            .expect("the projects area is carried");
        let row = |path: &str| {
            projects
                .keys
                .iter()
                .find(|key| key.path == path)
                .unwrap_or_else(|| panic!("{path} names no carried key"))
        };
        let acme = row("orgs.Acme.Corp.name");
        assert_eq!(acme.group, vec!["Acme.Corp".to_owned()]);
        assert_eq!(acme.leaf, "name");
        let beta = row("orgs.Beta.name");
        assert_eq!(beta.group, vec!["Beta".to_owned()]);
        assert_ne!(acme.group, beta.group, "two orgs do not share a group");
        let slack = row("orgs.Acme.Corp.slack.workspace");
        assert_eq!(slack.group, vec!["Acme.Corp".to_owned()]);
        assert_eq!(slack.leaf, "workspace");
    }

    /// A dotted display name, org and project each stay one name in the
    /// split, which the round-2 test's fixture could not exercise.
    #[test]
    fn a_dotted_account_org_and_project_stay_whole() {
        let config = load(TWO_ORGS);
        let document = document(&config);
        let find = |area: &str, path: &str| {
            document
                .areas
                .iter()
                .find(|candidate| candidate.id == area)
                .and_then(|area| area.keys.iter().find(|key| key.path == path))
                .unwrap_or_else(|| panic!("{path} names no carried key"))
        };
        let token = find("accounts", "accounts.Acme.Corp.token");
        assert_eq!(token.group, vec!["Acme.Corp".to_owned()]);
        assert_eq!(token.leaf, "token");
        let model = find("projects", "orgs.Acme.Corp.projects.api.v2.model");
        assert_eq!(model.group, vec!["Acme.Corp".to_owned(), "api.v2".to_owned()]);
        assert_eq!(model.leaf, "model");
    }

    /// Each effect class has at least one key, so the document cannot carry a
    /// class no key ever wears.
    #[test]
    fn every_effect_class_has_a_key() {
        for class in [EffectClass::Live, EffectClass::NextSession, EffectClass::Restart] {
            assert!(all_keys().any(|key| key.class == class), "no key carries {class:?}");
        }
    }

    /// Every catalogue entry resolves a row from the every-key fixture, so a
    /// resolver that forgot its value cannot pass as a carried key.
    #[test]
    fn every_catalogued_key_resolves_a_row() {
        let config = load(EVERY_KEY);
        for key in all_keys() {
            assert!(
                !(key.rows)(&config).is_empty(),
                "{} resolved no row from a config that sets it",
                key.path,
            );
        }
    }

    /// The document's engine choices are the loader's accepted set, both ways:
    /// every choice parses, and every engine the type carries is offered.
    #[test]
    fn the_engine_choices_are_the_loaders_accepted_set() {
        use forge_agent::client::Engine;
        for value in ENGINES {
            assert!(
                Engine::from_stored(value).is_some(),
                "the document offers '{value}' and the loader must accept it",
            );
        }
        for engine in Engine::ALL {
            assert!(
                ENGINES.contains(&engine.as_stored()),
                "the loader accepts '{}' and the document must offer it",
                engine.as_stored(),
            );
        }
    }

    /// The document's effort choices are the canonical levels, each parsing
    /// and round-tripping to its own spelling; the hand-written `forge.toml`
    /// also accepts `extra_high` as a load-only alias for `xhigh` that is not
    /// among the choices.
    #[test]
    fn the_effort_choices_are_canonical_and_extra_high_is_a_load_alias() {
        use forge_primitives::EffortLevel;
        for value in EFFORT_LEVELS {
            let level = EffortLevel::from_stored(value).unwrap_or_else(|| {
                panic!("the document offers '{value}' and the loader must accept it")
            });
            assert_eq!(level.as_stored(), *value, "'{value}' round-trips to its own spelling");
        }
        assert_eq!(
            EffortLevel::from_stored("extra_high"),
            Some(EffortLevel::Xhigh),
            "the load accepts extra_high as an alias for xhigh",
        );
        assert!(
            !EFFORT_LEVELS.contains(&"extra_high"),
            "the catalogue offers the five canonical levels only",
        );
    }

    /// The engine rows carry each level's own value - a project shows what
    /// its own key sets, and an unset one crosses as null so the document
    /// carries what it inherits - and both levels are choice edits over the
    /// same accepted set.
    #[test]
    fn the_engine_rows_carry_each_levels_own_value() {
        let config = load(
            r#"
[[orgs]]
name = "Org"
accounts = ["A"]
engine = "forge"

[[orgs.projects]]
name = "own"
path = "/tmp/own"
engine = "cli"

[[orgs.projects]]
name = "inherits"
path = "/tmp/inherits"

[[orgs]]
name = "Bare"
accounts = ["A"]

[[orgs.projects]]
name = "one"
path = "/tmp/bare-one"

[[accounts]]
display_name = "A"
provider = "anthropic"
token = "t"
models = ["m"]
"#,
        );
        let document = document(&config);
        let find = |path: &str| {
            document
                .areas
                .iter()
                .flat_map(|area| &area.keys)
                .find(|key| key.path == path)
                .unwrap_or_else(|| panic!("{path} has no row"))
        };

        let org = find("orgs.Org.engine");
        assert_eq!(org.value, serde_json::json!("forge"), "the org's own value");
        assert_eq!(org.class, EffectClass::NextSession, "read when a session opens");
        assert_eq!(org.edit.kind, forge_primitives::EditKind::Enum);
        assert_eq!(
            org.edit.allowed,
            vec!["cli".to_owned(), "forge".to_owned()],
            "the document's choices are the loader's accepted set",
        );
        assert_eq!(org.group, vec!["Org".to_owned()]);

        let own = find("orgs.Org.projects.own.engine");
        assert_eq!(own.value, serde_json::json!("cli"), "a project's own key is what it sets");
        let inherits = find("orgs.Org.projects.inherits.engine");
        assert_eq!(
            inherits.value,
            serde_json::Value::Null,
            "an unset project key crosses as null, so the document can carry what it inherits",
        );
        assert_eq!(inherits.edit.allowed, org.edit.allowed, "one accepted set for both levels");
        assert_eq!(inherits.group, vec!["Org".to_owned(), "inherits".to_owned()]);

        // **An org that sets no engine still carries its row**, as null with
        // the same choices: filtering the row away would leave no door to set
        // an org engine for the first time.
        let bare = find("orgs.Bare.engine");
        assert_eq!(
            bare.value,
            serde_json::Value::Null,
            "an unset org crosses as null rather than vanishing",
        );
        assert_eq!(bare.edit.kind, forge_primitives::EditKind::Enum);
        assert_eq!(bare.edit.allowed, org.edit.allowed, "and offers the same accepted set");
    }

    /// **A `settings__get` answer states the engine a scope runs**, not just
    /// the word the file holds: an unset org and an unset project answer the
    /// built-in, an inheriting project answers its org's key, and a
    /// project's own key answers itself. The document row above stays raw
    /// because the unset guard reads it.
    #[test]
    fn a_get_answer_states_the_resolved_engine() {
        use forge_agent::client::Engine;

        let config = load(
            r#"
[[orgs]]
name = "Org"
accounts = ["A"]
engine = "cli"

[[orgs.projects]]
name = "own"
path = "/tmp/own"
engine = "forge"

[[orgs.projects]]
name = "inherits"
path = "/tmp/inherits"

[[orgs]]
name = "Bare"
accounts = ["A"]

[[orgs.projects]]
name = "one"
path = "/tmp/bare-one"

[[accounts]]
display_name = "A"
provider = "anthropic"
token = "t"
models = ["m"]
"#,
        );
        assert_eq!(resolved_engine_at(&config, "orgs.Org.engine"), Some(Engine::Cli));
        assert_eq!(
            resolved_engine_at(&config, "orgs.Org.projects.own.engine"),
            Some(Engine::Forge),
            "a project's own key answers itself",
        );
        assert_eq!(
            resolved_engine_at(&config, "orgs.Org.projects.inherits.engine"),
            Some(Engine::Cli),
            "an inheriting project answers its org's key",
        );
        assert_eq!(
            resolved_engine_at(&config, "orgs.Bare.engine"),
            Some(Engine::Forge),
            "an unset org answers the built-in",
        );
        assert_eq!(
            resolved_engine_at(&config, "orgs.Bare.projects.one.engine"),
            Some(Engine::Forge),
            "an unset project answers the built-in",
        );
        assert_eq!(
            resolved_engine_at(&config, "orgs.Bare.projects.one.model"),
            None,
            "only an engine key answers an engine",
        );
    }

    /// **The index and `settings__get` agree on presence.** A project with
    /// no model, a loader-defaulted key and an inherited engine read
    /// `unset` in the index, and the same predicate answers `set: false`
    /// for them; a key the file names reads `set`.
    #[test]
    fn the_index_state_is_the_files_own_presence() {
        let config = load(
            r#"
[[orgs]]
name = "Org"
accounts = ["A"]

[[orgs.projects]]
name = "plain"
path = "/tmp/plain"
max_threads = 3

[[accounts]]
display_name = "A"
provider = "anthropic"
token = "t"
models = ["m"]
"#,
        );
        let document = document(&config);
        let text = index_text(&config, &document, "Org", "plain");
        let line = |key: &str| {
            text.lines()
                .find(|line| line.contains(key))
                .unwrap_or_else(|| panic!("no line for {key}: {text}"))
                .to_owned()
        };
        assert!(
            line("orgs[].projects[].model").contains("  unset  "),
            "{}",
            line("orgs[].projects[].model")
        );
        assert!(line("server.port").contains("  unset  "), "a loader default is not a file key");
        assert!(line("orgs[].projects[].max_threads").contains("  set  "), "a file key reads set");
        assert!(
            line("orgs[].engine").contains("  unset  "),
            "the built-in engine is not a file key"
        );

        // The same predicate the get surface answers from.
        let presence = FilePresence::new(&config);
        assert!(!presence.row_is_set("orgs[].projects[].model", "orgs.Org.projects.plain.model"));
        assert!(!presence.row_is_set("server.port", "server.port"));
        assert!(!presence.row_is_set("orgs[].engine", "orgs.Org.engine"));
        assert!(presence.row_is_set(
            "orgs[].projects[].max_threads",
            "orgs.Org.projects.plain.max_threads",
        ));

        // The header is shipped text a caller reads before acting: it
        // states what `unset` means, which is the same predicate.
        assert!(
            text.contains(
                "`unset` means forge.toml does not name the key; settings__get answers its \
                 effective value, so a key with a built-in still reads one."
            ),
            "the index header states the split: {text}",
        );
    }

    /// **Every repeated table's branch finds a key the file sets.** A branch
    /// answering None would mark configured credentials unset in both the
    /// index and the get answer, so one set key per table is pinned.
    #[test]
    fn presence_finds_a_set_key_in_every_repeated_table() {
        let config = load(
            r#"
[env]
GLOBAL_FLAG = "1"
"MY.DOTTED.KEY" = "1"

[[accounts]]
display_name = "Primary"
provider = "openrouter"
base_url = "https://openrouter.ai/api"
token = "t"
models = ["glm-5.3-flash"]
model_slugs = { "glm-5.3-flash" = "z-ai/glm-5.3-flash" }
model_aliases = { "glm-5.3-flash" = ["glm-flash"] }

[accounts.env]
PROVIDER_FLAG = "1"

[[slack]]
workspace = "Test Slack"
token = "xoxb-test"

[models."glm-5.3-flash"]
auto_compact_window = 1024

[[orgs]]
name = "Org"
accounts = ["Primary"]

[orgs.slack]
workspace = "Test Slack"

[[orgs.projects]]
name = "proj"
path = "/tmp/proj"
model = "glm-5.3-flash"

[orgs.projects.env]
PROJECT_FLAG = "1"
"#,
        );
        let document = document(&config);
        let presence = FilePresence::new(&config);
        for (pattern, path) in [
            ("accounts[].token", "accounts.Primary.token"),
            ("accounts[].env.*", "accounts.Primary.env.PROVIDER_FLAG"),
            ("accounts[].model_slugs.*", "accounts.Primary.model_slugs.glm-5.3-flash"),
            ("accounts[].model_aliases.*", "accounts.Primary.model_aliases.glm-5.3-flash"),
            ("slack[].token", "slack.Test Slack.token"),
            ("models.*.auto_compact_window", "models.glm-5.3-flash.auto_compact_window"),
            ("env.*", "env.GLOBAL_FLAG"),
            // A quoted env name may contain dots; the env.* lookup takes the
            // rest whole rather than splitting it into a table walk.
            ("env.*", "env.MY.DOTTED.KEY"),
            ("orgs[].slack.workspace", "orgs.Org.slack.workspace"),
            ("orgs[].projects[].env.*", "orgs.Org.projects.proj.env.PROJECT_FLAG"),
        ] {
            assert!(presence.row_is_set(pattern, path), "{path} must read set");
        }
        let text = index_text(&config, &document, "Org", "proj");
        let line_for = |pattern: &str| {
            text.lines()
                .find(|line| line.trim_start().starts_with(&format!("{pattern}  ")))
                .unwrap_or_else(|| panic!("no exact line for {pattern}: {text}"))
        };
        for key in [
            "accounts[].token",
            "accounts[].env.*",
            "accounts[].model_slugs.*",
            "accounts[].model_aliases.*",
            "slack[].token",
            "models.*.auto_compact_window",
            "env.*",
            "orgs[].slack.workspace",
            "orgs[].projects[].env.*",
        ] {
            let line = line_for(key);
            assert!(line.contains("  set  "), "{key} reads set in the index: {line}");
        }
    }

    /// **The index agrees with get on a rowless file-named key.** The loader
    /// drops the gateway keys from every env layer, so a table holding only
    /// those names no document row; the index still reads set because the
    /// file names one.
    #[test]
    fn the_index_reads_a_rowless_env_key_as_set() {
        let config = load(
            r#"
[env]
ANTHROPIC_API_KEY = "x"

[[orgs]]
name = "Org"
accounts = ["A"]

[[orgs.projects]]
name = "proj"
path = "/tmp/proj"

[[accounts]]
display_name = "A"
provider = "anthropic"
token = "t"
models = ["m"]

[accounts.env]
ANTHROPIC_BASE_URL = "https://example.invalid/api"
"#,
        );
        let document = document(&config);
        let text = index_text(&config, &document, "Org", "proj");
        let line_for = |pattern: &str| {
            text.lines()
                .find(|line| line.trim_start().starts_with(&format!("{pattern}  ")))
                .unwrap_or_else(|| panic!("no exact line for {pattern}: {text}"))
        };
        for pattern in ["env.*", "accounts[].env.*"] {
            assert!(
                line_for(pattern).contains("  set  "),
                "{pattern} reads set: {}",
                line_for(pattern)
            );
        }
        assert!(FilePresence::new(&config).row_is_set("env.*", "env.ANTHROPIC_API_KEY"));
    }

    /// The document covers the thirteen areas.
    #[test]
    fn the_document_covers_every_area() {
        let config = load(EVERY_KEY);
        let document = document(&config);
        assert_eq!(document.areas.len(), AREAS.len(), "every area is carried");
        for area in &document.areas {
            assert!(!area.keys.is_empty(), "area {} carries no key", area.id);
        }
    }

    /// An axis the file does not set crosses as `null`, not as the display
    /// default: a client draws the built-in, and the client's axes path never
    /// applies a name it would resolve to nothing.
    #[test]
    fn an_unset_client_axis_is_null_in_the_document() {
        let raw = EVERY_KEY
            .replace("[client]\nmark = \"panes\"\ntheme = \"dark\"\nfont = \"system\"\n", "");
        assert!(!raw.contains("[client]"), "precondition: the client table was removed");
        let config = load(&raw);
        let document = document(&config);
        let client = document
            .areas
            .iter()
            .find(|area| area.id == "client")
            .expect("the client area is carried");
        for path in ["client.mark", "client.theme", "client.font"] {
            let key = client
                .keys
                .iter()
                .find(|key| key.path == path)
                .unwrap_or_else(|| panic!("{path} has no row"));
            assert_eq!(
                key.value,
                serde_json::Value::Null,
                "{path} must carry the raw unset value, not a display default",
            );
        }
    }

    /// **The budget crosses the loader as the file wrote it.** A key that only
    /// ever read its default would never notice the one file that sets it,
    /// and the budget is a value a reader will want to tune.
    #[test]
    fn a_non_default_conversation_budget_crosses_the_loader() {
        let changed = EVERY_KEY.replace(
            "conversation_memory_budget_bytes = 2147483648",
            "conversation_memory_budget_bytes = 268435456",
        );
        let loaded = load(&changed);
        assert_eq!(
            loaded.server.conversation_memory_budget_bytes, 268_435_456,
            "the file's value, not the default",
        );
    }

    /// **An unset numeric key reports its shipped default.** The budget
    /// carries the resolved value the transport runs with, and the chunk
    /// ceiling reports the default the book documents.
    #[test]
    fn unset_numeric_keys_report_their_shipped_defaults() {
        const BASE: &str = r#"
[[orgs]]
name = "O"
accounts = ["A"]

[[orgs.projects]]
name = "P"
path = "/tmp/p"

[[accounts]]
display_name = "A"
provider = "anthropic"
token = "t"
models = ["m"]
"#;
        let config = load(BASE);
        let document = document(&config);
        let server = document
            .areas
            .iter()
            .find(|area| area.id == "server")
            .expect("the server area is carried");
        let key = server
            .keys
            .iter()
            .find(|key| key.path == "server.conversation_memory_budget_bytes")
            .expect("the budget has a row");
        assert_eq!(
            key.value,
            serde_json::json!(536_870_912),
            "the document shows the default the transport runs with",
        );

        let raw = EVERY_KEY.replace("chunk_tokens = 512\n", "");
        assert!(!raw.contains("chunk_tokens"), "precondition: the key is unset");
        let config = load(&raw);
        let key = all_keys()
            .find(|key| key.path == "dictate.chunk_tokens")
            .expect("the chunk ceiling is catalogued");
        let row = (key.rows)(&config).into_iter().next().expect("the key resolves a row");
        assert_eq!(
            row.value,
            serde_json::json!(400),
            "an unset chunk_tokens reports the default the book documents"
        );
    }

    /// A class split inside one table stays split in the reload summary: a
    /// live cap is not reported as a restart, and a port is not reported as
    /// live.
    #[test]
    fn the_reload_reports_each_key_by_its_own_class() {
        let previous = load(EVERY_KEY);
        let changed = EVERY_KEY
            .replace("first_frame_cap_kb = 64", "first_frame_cap_kb = 128")
            .replace("port = 8790", "port = 8791")
            .replace("https://gotify.test", "https://gotify.example")
            .replace("shell = \"/bin/zsh\"", "shell = \"/bin/bash\"")
            .replace("idle_minutes = 15", "idle_minutes = 20")
            .replace(
                "startup_gate = \"/opt/forge/gate.sh\"",
                "startup_gate = \"/opt/forge/next-gate.sh\"",
            );
        let next = load(&changed);
        let reload = diff(&previous, &next);
        assert!(
            reload.changed.iter().any(|key| key == "server.first_frame_cap_kb"),
            "the cap is live: {reload:?}",
        );
        assert!(
            reload.restart_only.iter().any(|key| key == "gotify.url"),
            "the stream captured its url at boot, so the change needs a restart: {reload:?}",
        );
        assert!(
            !reload.changed.iter().any(|key| key.starts_with("gotify.")),
            "a stream's url is not applied live: {reload:?}",
        );
        assert!(
            reload.restart_only.iter().any(|key| key == "server.port"),
            "the port needs a restart: {reload:?}",
        );
        assert!(
            !reload.changed.iter().any(|key| key == "server.port"),
            "the port is not live: {reload:?}",
        );
        assert!(
            reload.restart_only.iter().any(|key| key == "server.startup_gate"),
            "the gate runs only on the boot path, so an edit needs a restart: {reload:?}",
        );
        assert!(
            !reload.changed.iter().any(|key| key == "server.startup_gate"),
            "an edited gate is never reported as applied, because it is not run again: \
             {reload:?}",
        );
        assert!(
            reload.changed.iter().any(|key| key == "terminal.idle_minutes"),
            "the idle clock reads live: {reload:?}",
        );
        assert!(
            reload.changed.iter().any(|key| key == "terminal.shell"),
            "a shell change applies at the next terminal spawn, not a restart: {reload:?}",
        );
        assert!(
            matches!(
                all_keys().find(|key| key.path == "terminal.shell").map(|key| key.class),
                Some(EffectClass::NextSession)
            ),
            "the shell's class is next session",
        );
    }

    /// The voice area holds both directions: every `[dictate]` and `[tts]`
    /// key is carried there rather than under the client that captures, and
    /// the client area carries only its own keys.
    #[test]
    fn the_voice_area_holds_both_directions() {
        let config = load(EVERY_KEY);
        let document = document(&config);
        let voice = document
            .areas
            .iter()
            .find(|area| area.id == "voice")
            .expect("the voice area is carried");
        let voice_patterns: BTreeSet<&str> =
            voice.keys.iter().map(|key| key.pattern.as_str()).collect();
        let catalogue_voice: BTreeSet<&str> = all_keys()
            .filter(|key| key.path.starts_with("dictate.") || key.path.starts_with("tts."))
            .map(|key| key.path)
            .collect();
        assert_eq!(
            voice_patterns, catalogue_voice,
            "every [dictate] and [tts] key is carried in the voice area",
        );
        assert!(
            voice
                .keys
                .iter()
                .all(|key| key.path.starts_with("dictate.") || key.path.starts_with("tts.")),
            "no other table's key rides in the voice area",
        );
        assert!(
            voice.keys.iter().any(|key| key.path == "tts.voice"),
            "the speaking voice is a setting",
        );
        let groups: BTreeSet<Vec<String>> =
            voice.keys.iter().map(|key| key.group.clone()).collect();
        assert_eq!(
            groups,
            [vec!["dictate".to_owned()], vec!["tts".to_owned()]].into_iter().collect(),
            "each direction is carried as its own box in the one voice area",
        );
        let client = document
            .areas
            .iter()
            .find(|area| area.id == "client")
            .expect("the client area is carried");
        let client_patterns: BTreeSet<&str> =
            client.keys.iter().map(|key| key.pattern.as_str()).collect();
        let catalogue_client: BTreeSet<&str> =
            all_keys().filter(|key| key.path.starts_with("client.")).map(|key| key.path).collect();
        assert_eq!(client_patterns, catalogue_client, "the client area carries its own keys only");
    }

    /// A config that did not move carries the same document, so a reload can
    /// skip the push.
    #[test]
    fn an_unchanged_file_carries_an_equal_document() {
        let previous = load(EVERY_KEY);
        let next = load(EVERY_KEY);
        assert_eq!(document(&previous), document(&next));
    }

    /// A changed file carries a changed document even for a restart-only key:
    /// the document shows the new value though the reload applies nothing
    /// live, so a served document cannot lag the file it was built from.
    #[test]
    fn a_changed_restart_only_key_changes_the_document() {
        let previous = load(EVERY_KEY);
        let next = load(&EVERY_KEY.replace("https://gotify.test", "https://gotify.example"));
        let reload = diff(&previous, &next);
        assert!(
            reload.restart_only.iter().any(|key| key == "gotify.url"),
            "the stream captured its url at boot: {reload:?}",
        );
        assert_ne!(
            document(&previous),
            document(&next),
            "the document's value moves with the file",
        );
    }

    /// Keys may hold dots (`glm-5.3-flash`), so the walk separates
    /// segments with a character no key carries.
    const SEP: char = '\u{1f}';

    fn collect_leaves(prefix: &str, value: &toml::Value, out: &mut Vec<String>) {
        match value {
            toml::Value::Table(table) => {
                for (key, value) in table {
                    let path =
                        if prefix.is_empty() { key.clone() } else { format!("{prefix}{SEP}{key}") };
                    collect_leaves(&path, value, out);
                }
            }
            toml::Value::Array(items) if items.iter().all(toml::Value::is_table) => {
                for item in items {
                    collect_leaves(&format!("{prefix}{SEP}[]"), item, out);
                }
            }
            _ => out.push(prefix.to_owned()),
        }
    }

    fn normalize_path(path: &str) -> String {
        let segments: Vec<&str> = path.split(SEP).collect();
        let mut out = String::new();
        for (index, segment) in segments.iter().enumerate() {
            let previous = index.checked_sub(1).map_or("", |i| segments[i]);
            let before = index.checked_sub(2).map_or("", |i| segments[i]);
            let wildcard = previous == "env"
                || (previous == "[]" && before == "env")
                || previous == "model_slugs"
                || previous == "model_aliases"
                || (index == 1 && segments[0] == "models");
            let value = if wildcard { "*" } else { *segment };
            if value == "[]" {
                out.push_str("[]");
            } else if out.is_empty() {
                out.push_str(value);
            } else {
                out.push('.');
                out.push_str(value);
            }
        }
        out
    }

    const TWO_PROJECTS: &str = r#"
[[accounts]]
display_name = "Primary"
provider = "anthropic"
token = "t"
models = ["claude-sonnet-5"]

[[orgs]]
name = "Acme"
accounts = ["Primary"]

[[orgs.projects]]
name = "one"
path = "/tmp/one"

[[orgs.projects]]
name = "two"
path = "/tmp/two"
env_file = "/tmp/two.env"

[models."claude-sonnet-5"]
"#;

    /// The index is the catalogue, not the document: one line per accepted
    /// key, and no value anywhere.
    #[test]
    fn the_index_carries_the_catalogue_and_no_value() {
        let config = load(EVERY_KEY);
        let document = document(&config);

        let text = index_text(&config, &document, "TestOrg", "proj");

        let entries = text.lines().filter(|line| line.starts_with("  ")).count();
        assert_eq!(
            entries,
            all_keys().count(),
            "the index's key set is the catalogue's, not a hand-written list: {text}",
        );
        for key in all_keys() {
            assert!(text.contains(key.path), "`{}` is missing from the index", key.path);
        }
        assert!(
            text.lines().any(|line| line.trim_start().starts_with("server.startup_gate  ")),
            "the boot gate is a key a reader can address: {text}",
        );
        assert!(
            !text.contains("https://openrouter.ai/api"),
            "a value leaked into the index: {text}",
        );
        assert!(!text.contains("PROVIDER_FLAG"), "an env value leaked: {text}");
        assert!(
            !text.contains("sk-settings-index-sentinel"),
            "an account token leaked into the index: {text}",
        );
    }

    /// The index teaches the caller the keys it can address, so another
    /// project's instance is not listed - its pattern still is.
    #[test]
    fn the_index_lists_the_callers_own_project_and_not_another() {
        let config = load(TWO_PROJECTS);
        let document = document(&config);

        let text = index_text(&config, &document, "Acme", "one");

        assert!(text.contains("Acme/one"), "the caller's project is named: {text}");
        assert!(!text.contains("Acme/two"), "another project's instance is not listed: {text}");
        assert!(text.contains("orgs[].projects[].model"), "the shape is still the catalogue's");

        let line = |pattern: &str| {
            text.lines()
                .find(|line| line.trim_start().starts_with(&format!("{pattern}  ")))
                .unwrap_or_else(|| panic!("`{pattern}` is missing: {text}"))
        };
        assert!(
            line("orgs[].projects[].env_file").contains("unset"),
            "another project's env file does not mark the caller's index as set",
        );
        assert!(
            line("models.*.auto_compact_window").contains("unset"),
            "the resolver's `not set` placeholder is not a setting: {}",
            line("models.*.auto_compact_window"),
        );

        let other = index_text(&config, &document, "Acme", "two");
        let line = other
            .lines()
            .find(|line| line.trim_start().starts_with("orgs[].projects[].env_file  "))
            .expect("the pattern is listed");
        assert!(line.contains("set"), "the caller's own env file reads as set: {line}");
    }

    /// A tool's key resolves to the row the writer locates by, and an
    /// unknown key resolves to nothing rather than to a guess.
    #[test]
    fn a_target_is_the_documents_own_row() {
        let config = load(EVERY_KEY);
        let document = document(&config);

        let resolved = target(&document, "accounts.Primary.token").expect("the row exists");
        assert_eq!(resolved.pattern, "accounts[].token");
        assert_eq!(resolved.area, "accounts");
        assert_eq!(resolved.current, json!("sk-settings-index-sentinel"));
        assert!(target(&document, "accounts.Nobody.token").is_none());
    }

    /// **A path that reads two ways names both accounts**, so the caller can
    /// pick the one the config declares: `accounts.One.env.token` is the
    /// declared account's env key, and only its second reading names an
    /// account called `One.env`.
    #[test]
    fn an_ambiguous_account_path_names_every_reading() {
        let names = account_names("accounts.One.env.token");
        assert!(names.iter().any(|name| name == "One"), "{names:?}");
        assert!(names.iter().any(|name| name == "One.env"), "{names:?}");
        assert_eq!(account_names("accounts.One.token"), vec!["One".to_owned()]);
    }

    /// A catalogue key the config does not set emits no row, and still
    /// resolves: the index lists it as unset, so `settings__get` and
    /// `settings__set` must be able to address it.
    #[test]
    fn an_optional_key_the_config_does_not_set_still_resolves() {
        let config = load(TWO_PROJECTS);
        let document = document(&config);

        let project_key =
            resolve_target(&config, &document, "orgs.Acme.projects.one.env_file", &[])
                .expect("an unset project optional resolves");
        assert_eq!(project_key.pattern, "orgs[].projects[].env_file");
        assert_eq!(project_key.current, serde_json::Value::Null);

        let org_key = resolve_target(&config, &document, "orgs.Acme.slack.workspace", &[])
            .expect("an unset org optional resolves");
        assert_eq!(org_key.pattern, "orgs[].slack.workspace");
        assert_eq!(org_key.current, serde_json::Value::Null);

        let handoff =
            resolve_target(&config, &document, "orgs.Acme.projects.one.handoff.enabled", &[])
                .expect("an unset handoff key resolves");
        assert_eq!(handoff.pattern, "orgs[].projects[].handoff.enabled");

        assert!(
            resolve_target(&config, &document, "orgs.Acme.projects.nope.env_file", &[]).is_none(),
            "a project the config does not declare resolves to nothing",
        );
        assert!(
            resolve_target(&config, &document, "orgs.Nope.browser_profile", &[]).is_none(),
            "an org the config does not declare resolves to nothing",
        );

        // An account the config does not declare resolves only when the
        // same batch declares it; a declared one resolves either way.
        assert!(
            resolve_target(&config, &document, "accounts.New.token", &[]).is_none(),
            "an undeclared account resolves to nothing on its own",
        );
        let creating =
            resolve_target(&config, &document, "accounts.New.token", &["New".to_owned()])
                .expect("an account the batch declares resolves");
        assert_eq!(creating.pattern, "accounts[].token");
        assert!(creating.current.is_null(), "a created account's key starts unset");
    }

    /// The project a path belongs to is read off the config's own names, so
    /// a dotted project name stays one name.
    #[test]
    fn the_owning_project_is_read_off_the_path() {
        let config = load(TWO_PROJECTS);
        assert_eq!(
            owning_project(&config, "orgs.Acme.projects.two.max_threads")
                .map(|project| project.name.as_str()),
            Some("two"),
        );
        assert!(owning_project(&config, "server.port").is_none());
    }
}
