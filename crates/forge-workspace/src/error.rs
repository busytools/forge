//! Error types surfaced by `Workspace::new` and friends.

use std::path::PathBuf;

use thiserror::Error;

/// Reasons `Workspace::new` may fail.
#[derive(Debug, Error)]
pub enum WorkspaceError {
    #[error(
        "forge.toml not found at {}; create it with at least one [[orgs]] entry containing one [[orgs.projects]] entry",
        path.display()
    )]
    ConfigMissing { path: PathBuf },

    /// The parse failure as a reader acts on it: where it is, and why.
    /// `message` is the error's own words with any quoted value scrubbed
    /// and `at` its line and column (empty when it has none) - a value on
    /// the offending line can be a token, so neither the snippet nor the
    /// toml error itself (whose Debug carries the whole document) rides
    /// along (#2267).
    #[error("forge.toml at {} failed to parse{at}: {message}", path.display())]
    ConfigParse { path: PathBuf, at: String, message: String },

    #[error("forge.toml at {} is otherwise invalid: {message}", path.display())]
    ConfigInvalid { path: PathBuf, message: String },

    #[error("no [[orgs]] entries in forge.toml at {}", path.display())]
    NoOrgsConfigured { path: PathBuf },

    #[error("no [[orgs.projects]] entries across any org in forge.toml at {}", path.display())]
    NoProjectsConfigured { path: PathBuf },

    #[error("no [[accounts]] entries in forge.toml at {}", path.display())]
    NoAccountsConfigured { path: PathBuf },

    #[error("duplicate account display_name '{name}' in forge.toml at {}", path.display())]
    DuplicateAccount { path: PathBuf, name: String },

    #[error(
        "accounts missing provider in forge.toml at {}: {}. Each needs one of {}. If a line is \
         present, check it sits above that account's [accounts.env] table - below it TOML reads \
         it as an env key",
        path.display(),
        names.join(", "),
        forge_primitives::account::Provider::ACCEPTED,
    )]
    AccountsMissingProvider { path: PathBuf, names: Vec<String> },

    #[error(
        "account '{name}' in forge.toml at {} sets provider = \"openrouter\" with an \
         ANTHROPIC_BASE_URL that is not the API root; it must end in /api, as in \
         https://openrouter.ai/api",
        path.display()
    )]
    OpenrouterBaseUrlNotApiRoot { path: PathBuf, name: String },

    #[error(
        "project '{name}' in forge.toml at {} sets permission_mode = \"{value}\"; accepted values: {}",
        path.display(),
        forge_primitives::permission::PermissionMode::ACCEPTED
    )]
    ProjectInvalidPermissionMode { path: PathBuf, name: String, value: String },

    #[error(
        "org '{org}' in forge.toml at {} sets engine = \"{value}\"; accepted values: {}",
        path.display(),
        forge_agent::client::Engine::ACCEPTED
    )]
    OrgInvalidEngine { path: PathBuf, org: String, value: String },

    #[error(
        "project '{name}' in forge.toml at {} sets engine = \"{value}\"; accepted values: {}",
        path.display(),
        forge_agent::client::Engine::ACCEPTED
    )]
    ProjectInvalidEngine { path: PathBuf, name: String, value: String },

    #[error(
        "project '{name}' in forge.toml at {} sets document_roots entry '{root}', which is not absolute; every entry must be an absolute path, ~ or start with ~/",
        path.display()
    )]
    ProjectDocumentRootRelative { path: PathBuf, name: String, root: String },

    #[error(
        "gateway port 0 in forge.toml at {} is not usable; the port is fixed, not OS-assigned",
        path.display()
    )]
    GatewayPortInvalid { path: PathBuf },

    #[error(
        "gateway key '{key}' = 0 in forge.toml at {} is not usable; 0 would silently disable the mechanism it configures",
        path.display()
    )]
    GatewayRotationInvalid { path: PathBuf, key: &'static str },

    #[error(
        "models \"{model}\" in forge.toml at {} sets auto_compact_window = {value}, which is not usable; it must name a positive window in tokens, so remove the key to leave the engine's own resolution in place",
        path.display()
    )]
    ModelAutoCompactWindowInvalid { path: PathBuf, model: String, value: i64 },

    #[error(
        "models \"{model}\" in forge.toml at {} sets max_output_tokens = {value}, which is not usable; it must name a positive output-token ceiling, so remove the key to leave the engine's default in place",
        path.display()
    )]
    ModelMaxOutputTokensInvalid { path: PathBuf, model: String, value: i64 },

    #[error(
        "models \"{model}\" in forge.toml at {} sets max_context_tokens = {value}, which is not usable; it must name a positive context window in tokens, so remove the key to leave the engine's default in place",
        path.display()
    )]
    ModelMaxContextTokensInvalid { path: PathBuf, model: String, value: i64 },

    #[error(
        "models \"{model}\" in forge.toml at {} sets max_thinking_tokens = {value}, which is not usable; it must name a positive thinking budget in tokens, so remove the key to leave thinking at the engine's default",
        path.display()
    )]
    ModelMaxThinkingTokensInvalid { path: PathBuf, model: String, value: i64 },

    #[error(
        "models \"{model}\" in forge.toml at {} sets effort = \"{value}\", which is not usable; it must name one of low, medium, high, xhigh or max (extra_high is accepted as an alias for xhigh), so remove the key to leave the launch settings' effortLevel (default max) in place",
        path.display()
    )]
    ModelEffortInvalid { path: PathBuf, model: String, value: String },

    #[error(
        "models \"{model}\" in forge.toml at {} sets both max_thinking_tokens and disable_thinking = true, which contradict each other; remove one of the two keys",
        path.display()
    )]
    ModelThinkingConflict { path: PathBuf, model: String },

    #[error(
        "the handoff table at {scope} in forge.toml at {} sets at_percent = {value}, which is not usable; it must name a share of the context window between 1 and 100, so remove the key for the {}% default",
        path.display(),
        crate::config::DEFAULT_HANDOFF_AT_PERCENT
    )]
    HandoffAtPercentInvalid { path: PathBuf, scope: String, value: u32 },

    #[error(
        "the handoff table at {scope} in forge.toml at {} sets after_compactions = 0, which is not usable; it must name a count of at least 1, so remove the key for the {} default",
        path.display(),
        crate::config::DEFAULT_HANDOFF_AFTER_COMPACTIONS
    )]
    HandoffAfterCompactionsInvalid { path: PathBuf, scope: String },

    #[error(
        "documents max_size_mib = {value} in forge.toml at {} is not usable; it must name a positive ceiling in MiB, so remove the key for the {} MiB default",
        path.display(),
        crate::config::DEFAULT_DOCUMENT_MAX_MIB
    )]
    DocumentCeilingInvalid { path: PathBuf, value: u64 },

    #[error(
        "documents max_size_mib = {value} in forge.toml at {} is over the wire's ceiling; a document crosses the socket base64-encoded and the client socket refuses a compressed frame inflated past 256 MiB, so the most a ceiling can name is {} MiB - remove the key for the {} MiB default",
        path.display(),
        crate::config::DOCUMENT_MAX_MIB_LIMIT,
        crate::config::DEFAULT_DOCUMENT_MAX_MIB
    )]
    DocumentCeilingTooLarge { path: PathBuf, value: u64 },

    #[error(
        "[usage] poll_seconds = 0 in forge.toml at {} is not usable; it must name a positive interval in seconds, so remove the key for the {} second default",
        path.display(),
        crate::config::DEFAULT_USAGE_POLL_SECONDS
    )]
    UsagePollIntervalInvalid { path: PathBuf },

    #[error(
        "sessions.heal_attempts = 0 in forge.toml at {} is not usable; it must name at least one restart, so remove the key for the {} default",
        path.display(),
        crate::config::DEFAULT_HEAL_ATTEMPTS
    )]
    SessionsHealAttemptsInvalid { path: PathBuf },

    #[error(
        "sessions.{key} = \"{value}\" in forge.toml at {} is not a duration; write a number with its unit, as in \"5s\", \"30s\" or \"2m\"",
        path.display()
    )]
    SessionsDurationInvalid { path: PathBuf, key: &'static str, value: String },

    #[error(
        "[sessions] heal_backoff in forge.toml at {} is empty; list at least one interval, or remove the key for the defaults",
        path.display()
    )]
    SessionsBackoffEmpty { path: PathBuf },

    #[error(
        "server port 0 in forge.toml at {} is not usable; the socket needs a port a client can be pointed at",
        path.display()
    )]
    ServerPortInvalid { path: PathBuf },

    #[error(
        "server port {port} in forge.toml at {} is the port the gateway binds; the two listeners need a port each",
        path.display()
    )]
    ServerPortTakenByGateway { path: PathBuf, port: u16 },

    #[error(
        "server startup_gate = \"{value}\" in forge.toml at {} is not an absolute path; the boot executes it directly, and a relative path would name a different program depending on where forge was launched",
        path.display()
    )]
    ServerStartupGateNotAbsolute { path: PathBuf, value: String },

    #[error(
        "client {key} = \"{value}\" in forge.toml at {} names nothing forge ships; this key picks by name, never by path",
        path.display()
    )]
    ClientNameUnknown { path: PathBuf, key: &'static str, value: String },

    #[error(
        "account '{name}' in forge.toml at {} declares a base-url provider but has no base_url key",
        path.display()
    )]
    AccountProviderNeedsBaseUrl { path: PathBuf, name: String },

    #[error(
        "account '{name}' in forge.toml at {} is missing the required token key",
        path.display()
    )]
    AccountTokenRequired { path: PathBuf, name: String },

    #[error(
        "account '{name}' in forge.toml at {} declares no models; every account must list the models it serves",
        path.display()
    )]
    AccountModelsRequired { path: PathBuf, name: String },

    #[error(
        "account in forge.toml at {} maps slug '{slug}' that is not in its models list",
        path.display()
    )]
    AccountSlugUndeclared { path: PathBuf, slug: String },

    #[error(
        "account in forge.toml at {} maps a blank slug for '{slug}'",
        path.display()
    )]
    AccountSlugBlank { path: PathBuf, slug: String },

    #[error(
        "account in forge.toml at {} declares model_aliases for '{alias}', which is not one of its models",
        path.display()
    )]
    AccountAliasUndeclared { path: PathBuf, alias: String },

    #[error(
        "account in forge.toml at {} declares an empty alias list for '{alias}'",
        path.display()
    )]
    AccountAliasEmpty { path: PathBuf, alias: String },

    #[error(
        "account in forge.toml at {} maps alias '{alias}' to more than one model: {}; an alias must name one model",
        path.display(),
        models.join(", ")
    )]
    AccountAliasDuplicated { path: PathBuf, alias: String, models: Vec<String> },

    #[error(
        "project '{name}' in forge.toml at {} sets model '{model}' that no account in its org declares; every session's first request would fail",
        path.display()
    )]
    ProjectModelUndeclared { path: PathBuf, name: String, model: String },

    #[error("duplicate org name '{name}' in forge.toml at {}", path.display())]
    DuplicateOrg { path: PathBuf, name: String },

    #[error(
        "duplicate project name '{name}' in forge.toml at {} (project names must be unique across all orgs)",
        path.display()
    )]
    DuplicateProject { path: PathBuf, name: String },

    #[error(
        "org '{org}' in forge.toml at {} has no [[orgs.projects]] entries",
        path.display()
    )]
    EmptyOrg { path: PathBuf, org: String },

    #[error(
        "org '{org}' in forge.toml at {} has an empty `accounts = []` list; list at least one account",
        path.display()
    )]
    EmptyOrgAccounts { path: PathBuf, org: String },

    #[error(
        "no account in org '{org}' serves project '{project}' model '{model}'; \
         accounts considered: {accounts}"
    )]
    NoAccountServesProjectModel { project: String, org: String, model: String, accounts: String },

    #[error(
        "every account in org '{org}' that serves project '{project}' model '{model}' is cooling; \
         soonest reset in {seconds}s"
    )]
    AllAccountsCooling { project: String, org: String, model: String, seconds: u64 },

    #[error(
        "project '{project}' in org '{org}' declares no model; a session's account is selected by \
         the model it serves"
    )]
    ProjectModelMissing { project: String, org: String },

    #[error(
        "session '{slot}' resolves to no project: it names no project in forge.toml. Add that \
         project, or start the session from one that is configured"
    )]
    SpawnResolvesToNoProject { slot: String },
    /// A spawn selected an account that the configuration no longer declares
    /// (a save, rename or edit dropped it while the spawn was in flight). The
    /// child would be bound to an undeclared account; the caller starts the
    /// session again.
    #[error(
        "session '{slot}' selected account '{account}', which the configuration no longer \
         declares (it was removed or renamed while the session was spawning); start the \
         session again"
    )]
    SpawnAccountRemoved { slot: String, account: String },
    /// A recovery spawn found the seat closed: the reader stopped it while
    /// the spawn was being prepared, and only an opening door may undo that.
    #[error("session '{slot}' was closed while its recovery spawn was in flight; the close stands")]
    SeatClosedDuringSpawn { slot: String },
    /// The stated spawn role and the target slot name different
    /// sessions. Both are caller statements, so a disagreement is a
    /// caller bug rather than something to resolve.
    #[error("spawn role {role:?} and target slot '{slot}' name different sessions")]
    SpawnRoleSlotDisagree { role: crate::protocol::SpawnRole, slot: String },

    #[error(
        "org '{org}' in forge.toml at {} references unknown account '{account}'; valid accounts: {valid}",
        path.display()
    )]
    UnknownOrgAccount { path: PathBuf, org: String, account: String, valid: String },

    #[error("no project named '{name}' in forge.toml at {}", path.display())]
    ProjectNotFound { name: String, path: PathBuf },

    #[error(
        "the session store could not be read for ({org}, {project}, {label}); the spawn is refused \
         rather than starting a fresh session over an id that may already exist"
    )]
    SessionStoreUnreadable { org: String, project: String, label: String },

    #[error(
        "failed to create the forge config directory at {}: {source}. forge cannot persist state, crons, or the single-instance lock without a writable config dir",
        path.display()
    )]
    DataDirUnavailable {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },

    #[error(
        "a forge instance is already running on this config dir{}",
        pid.map_or(String::new(), |p| format!(" (PID {p})"))
    )]
    AlreadyRunning { pid: Option<u32> },

    /// The durable store holds rows the reserved-label migration could
    /// not leave unambiguous. Booting on it would start sessions under a
    /// seat nobody can name, so the boot stops and names the backup.
    #[error(
        "the durable store could not be migrated to the orchestrator label: {message}. \
         The pre-install backup's `latest` file is at {}",
        backup.display()
    )]
    ReservedLabelMigration { message: String, backup: PathBuf },
}
