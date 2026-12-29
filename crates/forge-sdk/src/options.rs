//! Configuration for spawning a `Client`.
//!
//! SDK's `ClaudeAgentOptions`.

use std::path::PathBuf;
use std::sync::Arc;

use crate::hooks::Hooks;
use std::collections::HashMap;

use crate::permissions::CanUseToolCallback;
pub use forge_primitives::{PermissionMode, SystemPromptKind};

/// Per-line callback used by [`Options::tee_inbound`] and
/// [`Options::tee_outbound`] to capture the wire bytes the SDK
/// exchanges with the `claude` subprocess. The callback receives
/// lines without a trailing newline.
pub type WireTee = Arc<dyn Fn(&str) + Send + Sync>;

/// Predicate used by [`Options::auto_approve_tool`] to short-circuit
/// the permission flow for trusted tool names (e.g. forge's host-native
/// tools).
pub type AutoApproveToolPredicate = Arc<dyn Fn(&str) -> bool + Send + Sync>;

/// Configuration for one `Client` invocation.
///
/// Construct via [`OptionsBuilder`] rather than populating directly.
#[derive(Clone)]
pub struct Options {
    /// Path or name of the `claude` binary to spawn.
    pub binary: String,
    /// Working directory for the subprocess. None → inherit current cwd.
    pub cwd: Option<PathBuf>,
    /// Session id to resume. Passed as `--resume <id>`. None → new session.
    pub resume: Option<String>,
    /// Model name. Passed as `--model <name>`. None → binary default.
    pub model: Option<String>,
    /// Permission flow.
    pub permission_mode: PermissionMode,
    /// Optional permission callback. When set, the `claude` binary asks
    /// this callback before invoking any tool.
    pub can_use_tool: Option<Arc<dyn CanUseToolCallback>>,
    /// Optional auto-approve predicate. When the CLI asks via
    /// `can_use_tool` whether a particular tool can run, forge-sdk
    /// consults this predicate first; tools that match are
    /// auto-approved without invoking the `can_use_tool` callback.
    /// Caller (forge-workspace via forge-agent) typically supplies a
    /// closure that auto-approves any tool it already opted into, so a
    /// permission prompt would just be noise.
    pub auto_approve_tool: Option<AutoApproveToolPredicate>,
    /// Host-native tools. When set, the host's catalogue is declared to the
    /// engine in the initialize control_request's `hostTools` field, and
    /// `host_tool_call` requests are answered by [`crate::host_tools::HostToolProvider::call`].
    pub host_tools: Option<Arc<dyn crate::host_tools::HostToolProvider>>,
    /// External MCP servers - stdio / SSE / HTTP. Mirrors the non-SDK
    /// variants of the CLI's `ClaudeAgentOptions` MCP servers option.
    /// These ride the `--mcp-config` JSON.
    pub external_mcp_servers: std::collections::HashMap<String, forge_primitives::McpServerConfig>,
    /// Registered hooks. Empty by default.
    pub hooks: Hooks,
    /// Tool names the model is allowed to invoke. Passed to the CLI as
    /// `--allowedTools <comma,list>`. Empty means "no explicit allowlist".
    pub allowed_tools: Vec<String>,
    /// Orthogonal permission-prompt tool. When set, passed as
    /// `--permission-prompt-tool <name>`.
    pub permission_prompt_tool_name: Option<String>,
    /// System prompt configuration. `None` = inherit CLI default.
    /// `Some` emits `--system-prompt`, `--system-prompt-file`, or
    /// `--append-system-prompt` depending on variant.
    pub system_prompt: Option<SystemPromptKind>,
    /// Turn limit. `--max-turns <n>`.
    pub max_turns: Option<u64>,
    /// Explicit session id for a new session (distinct from `resume`).
    /// `--session-id <id>`.
    pub session_id: Option<String>,
    /// Environment variables added to the subprocess env.
    pub env: HashMap<String, String>,
    /// Arbitrary forward flags - `{"flag": Some("v")}` emits
    /// `--flag v`, `{"flag": None}` emits a bare `--flag`.
    pub extra_args: HashMap<String, Option<String>>,
    /// Inbound wire tee. When set, the SDK invokes
    /// `callback(line)` for every stream-json line read from the
    /// subprocess stdout BEFORE decoding. Used by `forge-test-harness`'s
    /// engine parity matrix to capture the raw wire bytes. The callback
    /// receives lines without a trailing newline.
    pub tee_inbound: Option<WireTee>,
    /// Outbound wire tee. When set, the SDK invokes
    /// `callback(line)` for every stream-json line about to be
    /// written to the subprocess stdin. Counterpart to
    /// [`tee_inbound`](Self::tee_inbound). The callback receives
    /// lines without a trailing newline (the SDK strips it before
    /// invoking).
    pub tee_outbound: Option<WireTee>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            binary: "claude".into(),
            cwd: None,
            resume: None,
            model: None,
            permission_mode: PermissionMode::Ask,
            can_use_tool: None,
            auto_approve_tool: None,
            host_tools: None,
            external_mcp_servers: HashMap::new(),
            hooks: Hooks::default(),
            allowed_tools: Vec::new(),
            permission_prompt_tool_name: None,
            system_prompt: None,
            max_turns: None,
            session_id: None,
            env: HashMap::new(),
            extra_args: HashMap::new(),
            tee_inbound: None,
            tee_outbound: None,
        }
    }
}

impl std::fmt::Debug for Options {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Options")
            .field("binary", &self.binary)
            .field("cwd", &self.cwd)
            .field("resume", &self.resume)
            .field("model", &self.model)
            .field("permission_mode", &self.permission_mode)
            .field("can_use_tool", &self.can_use_tool.as_ref().map(|_| "<callback>"))
            .field("auto_approve_tool", &self.auto_approve_tool.as_ref().map(|_| "<predicate>"))
            .field("host_tools", &self.host_tools.as_ref().map(|_| "<provider>"))
            .field(
                "external_mcp_servers",
                &format!("<{} external>", self.external_mcp_servers.len()),
            )
            .field("hooks", &self.hooks)
            .field("allowed_tools", &self.allowed_tools)
            .field("permission_prompt_tool_name", &self.permission_prompt_tool_name)
            .field("system_prompt", &self.system_prompt)
            .field("max_turns", &self.max_turns)
            .field("session_id", &self.session_id)
            .field("env", &format!("<{} vars>", self.env.len()))
            .field("extra_args", &format!("<{} flags>", self.extra_args.len()))
            .field("tee_inbound", &self.tee_inbound.as_ref().map(|_| "<callback>"))
            .field("tee_outbound", &self.tee_outbound.as_ref().map(|_| "<callback>"))
            .finish()
    }
}

/// Builder for [`Options`].
#[derive(Clone, Default)]
pub struct OptionsBuilder {
    inner: Options,
}

impl std::fmt::Debug for OptionsBuilder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OptionsBuilder").field("inner", &self.inner).finish()
    }
}

impl OptionsBuilder {
    /// Start from defaults.
    pub fn new() -> Self {
        Self::default()
    }

    /// Override the `claude` binary path or name.
    pub fn binary(mut self, binary: impl Into<String>) -> Self {
        self.inner.binary = binary.into();
        self
    }

    /// Set the working directory for the subprocess.
    pub fn cwd(mut self, cwd: impl Into<PathBuf>) -> Self {
        self.inner.cwd = Some(cwd.into());
        self
    }

    /// Resume an existing session.
    pub fn resume(mut self, session_id: impl Into<String>) -> Self {
        self.inner.resume = Some(session_id.into());
        self
    }

    /// Override the model.
    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.inner.model = Some(model.into());
        self
    }

    /// Set the permission mode.
    pub fn permission_mode(mut self, mode: PermissionMode) -> Self {
        self.inner.permission_mode = mode;
        self
    }

    /// Register a permission callback. Any type implementing
    /// [`CanUseToolCallback`] works - including plain async functions
    /// via the blanket impl.
    pub fn can_use_tool<C>(mut self, callback: C) -> Self
    where
        C: CanUseToolCallback + 'static,
    {
        self.inner.can_use_tool = Some(Arc::new(callback));
        self
    }

    /// Auto-approve any tool whose name satisfies the predicate.
    /// forge-sdk consults this before invoking `can_use_tool`; the
    /// permission flow short-circuits with an allow decision for
    /// matches. Caller typically passes a closure over its own
    /// host-native tool names.
    pub fn auto_approve_tool<F>(mut self, predicate: F) -> Self
    where
        F: Fn(&str) -> bool + Send + Sync + 'static,
    {
        self.inner.auto_approve_tool = Some(Arc::new(predicate));
        self
    }

    /// Register the host-native tool provider. Its catalogue is declared in
    /// the initialize control_request's `hostTools` field, and its `call`
    /// answers every `host_tool_call` the engine sends.
    pub fn host_tools(mut self, provider: Arc<dyn crate::host_tools::HostToolProvider>) -> Self {
        self.inner.host_tools = Some(provider);
        self
    }

    /// Attach hooks.
    pub fn hooks(mut self, hooks: Hooks) -> Self {
        self.inner.hooks = hooks;
        self
    }

    /// Set the `--allowedTools` list explicitly.
    pub fn allowed_tools<I, S>(mut self, tools: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        self.inner.allowed_tools = tools.into_iter().map(Into::into).collect();
        self
    }

    /// Set an orthogonal permission-prompt tool name (CLI flag
    /// `--permission-prompt-tool`). Alternative to `can_use_tool` - the
    /// CLI invokes the named tool (typically via MCP) instead of routing
    /// permission requests to the SDK callback.
    pub fn permission_prompt_tool_name(mut self, name: impl Into<String>) -> Self {
        self.inner.permission_prompt_tool_name = Some(name.into());
        self
    }

    /// Set the system prompt.
    pub fn system_prompt(mut self, sp: SystemPromptKind) -> Self {
        self.inner.system_prompt = Some(sp);
        self
    }

    /// Cap the turn count.
    pub fn max_turns(mut self, n: u64) -> Self {
        self.inner.max_turns = Some(n);
        self
    }

    /// Set an explicit session id for a new session (distinct from `resume`).
    pub fn session_id(mut self, id: impl Into<String>) -> Self {
        self.inner.session_id = Some(id.into());
        self
    }

    /// Add one env var to the subprocess environment.
    pub fn env(mut self, k: impl Into<String>, v: impl Into<String>) -> Self {
        self.inner.env.insert(k.into(), v.into());
        self
    }

    /// Add one extra argv flag (pass `None` for bare flags).
    pub fn extra_arg(mut self, flag: impl Into<String>, value: Option<String>) -> Self {
        self.inner.extra_args.insert(flag.into(), value);
        self
    }

    /// Attach an inbound wire-tee callback. Receives every
    /// stream-json line read from the subprocess stdout (without
    /// trailing newline) before the SDK decodes it. Used by
    /// `forge-test-harness`'s engine parity matrix.
    pub fn tee_inbound(mut self, cb: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.inner.tee_inbound = Some(Arc::new(cb));
        self
    }

    /// Attach an outbound wire-tee callback. Receives every
    /// stream-json line about to be written to the subprocess stdin
    /// (without trailing newline). Counterpart to
    /// [`tee_inbound`](Self::tee_inbound).
    pub fn tee_outbound(mut self, cb: impl Fn(&str) + Send + Sync + 'static) -> Self {
        self.inner.tee_outbound = Some(Arc::new(cb));
        self
    }

    /// Finalise and return the `Options`.
    pub fn build(self) -> Options {
        self.inner
    }
}

#[cfg(test)]
mod tests_options_build {
    // Test-mod `use super::*;` brings the parent's full surface in; not every test consumes every item.
    #[allow(unused_imports)]
    use super::*;

    use std::path::PathBuf;

    use crate::{OptionsBuilder, PermissionMode};
    use forge_primitives::{PermissionDecision, ToolPermissionContext};

    #[test]
    fn default_options() {
        let opts = OptionsBuilder::new().build();
        assert_eq!(opts.binary, "claude");
        assert!(opts.cwd.is_none());
        assert!(opts.resume.is_none());
        assert_eq!(opts.permission_mode, PermissionMode::Ask);
        assert!(opts.model.is_none());
    }

    #[test]
    fn builder_sets_model_and_cwd() {
        let opts = OptionsBuilder::new().model("claude-opus-4-5").cwd("/tmp/project").build();
        assert_eq!(opts.model.as_deref(), Some("claude-opus-4-5"));
        assert_eq!(opts.cwd, Some(PathBuf::from("/tmp/project")));

        let opts = OptionsBuilder::new().allowed_tools(["Read", "Grep"]).build();
        assert_eq!(opts.allowed_tools, vec!["Read".to_string(), "Grep".into()]);

        let opts = OptionsBuilder::new().resume("sess_abc").build();
        assert_eq!(opts.resume.as_deref(), Some("sess_abc"));

        let opts = OptionsBuilder::new().permission_mode(PermissionMode::AcceptEdits).build();
        assert_eq!(opts.permission_mode, PermissionMode::AcceptEdits);

        let opts = OptionsBuilder::new().binary("/usr/local/bin/claude").build();
        assert_eq!(opts.binary, "/usr/local/bin/claude");

        let opts = OptionsBuilder::new().auto_approve_tool(|_: &str| true).build();
        assert!(opts.auto_approve_tool.is_some());

        let opts = OptionsBuilder::new()
            .can_use_tool(|_ctx: ToolPermissionContext| async move { PermissionDecision::allow() })
            .build();
        assert!(opts.can_use_tool.is_some());
    }

    #[test]
    fn auto_approve_tool_default_is_none() {
        let opts = OptionsBuilder::new().build();
        assert!(opts.auto_approve_tool.is_none());
    }
}
