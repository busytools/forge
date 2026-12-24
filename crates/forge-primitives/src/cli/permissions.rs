//! Permission decision wire-data - `ToolPermissionContext`,
//! `PermissionDecision`, `PermissionUpdate`,
//! `PermissionUpdateDestination`, `PermissionBehavior`,
//! `PermissionRuleValue`, and the rule vocabulary the CLI's permission
//! state is made of (`RuleSource`, `SessionRule`, `AllowRule`,
//! `DecisionReason`, `RuleParts`, `RuleValue`). The matching
//! `CanUseToolCallback` trait stays SDK-side because it owns
//! function-pointer dispatch.

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone)]
pub struct ToolPermissionContext {
    /// The tool the model wants to invoke (e.g. `"Edit"`, `"Bash"`).
    pub tool_name: String,
    /// The JSON input the model generated for the call.
    pub tool_input: Value,
    /// Identifier of THIS tool call (always present - used to correlate
    /// with the subsequent `ToolResult` in the stream). Matches the wire
    /// `tool_use_id` field.
    pub tool_use_id: String,
    /// Sub-agent identifier when the request came from a Task-spawned
    /// child agent. `None` for main-agent tool calls.
    pub agent_id: Option<String>,
    /// Permission-rule suggestions the CLI attached to this request.
    /// Typically populated when the user has in-flight workspace
    /// permission prompts. Wire shape:
    /// `ToolPermissionContext.suggestions` - populated
    /// from the `control_request`'s `permission_suggestions` list, with
    /// unrecognised entries dropped.
    pub suggestions: Vec<PermissionUpdate>,
    /// Path the CLI considered out-of-bounds when rejecting the tool
    /// call (e.g. an `Edit` against a file outside the workspace).
    /// `None` when the request is not path-scoped or the CLI didn't
    /// supply a value.
    pub blocked_path: Option<String>,
    /// Free-form reason the CLI surfaced for why the request needs
    /// human review (e.g. `"workspace not yet trusted"`). Pass-through
    /// for UIs that show it verbatim.
    pub decision_reason: Option<String>,
    /// Short title the CLI suggests for the prompt (e.g. `"Run tests"`).
    pub title: Option<String>,
    /// Display name for the tool call (often a humanised tool name).
    pub display_name: Option<String>,
    /// Long-form description the CLI suggests as additional context
    /// in the prompt body.
    pub description: Option<String>,
}

impl ToolPermissionContext {
    /// Construct a context. `suggestions` defaults to empty; use
    /// [`with_suggestions`](Self::with_suggestions) to attach parsed
    /// permission-rule hints.
    pub fn new(
        tool_name: impl Into<String>,
        tool_input: Value,
        tool_use_id: impl Into<String>,
        agent_id: Option<String>,
    ) -> Self {
        Self {
            tool_name: tool_name.into(),
            tool_input,
            tool_use_id: tool_use_id.into(),
            agent_id,
            suggestions: Vec::new(),
            blocked_path: None,
            decision_reason: None,
            title: None,
            display_name: None,
            description: None,
        }
    }

    /// Attach permission-rule suggestions parsed from the control
    /// request's `permission_suggestions` field.
    pub fn with_suggestions(mut self, suggestions: Vec<PermissionUpdate>) -> Self {
        self.suggestions = suggestions;
        self
    }

    /// Attach the optional display fields the CLI surfaces alongside
    /// `tool_name` / `tool_input` so UIs can render rich permission
    /// prompts ("the agent wants to `<title>`: `<description>`"). Each field
    /// is independently optional; callers pass `None` for ones the CLI
    /// didn't populate.
    pub fn with_display(
        mut self,
        blocked_path: Option<String>,
        decision_reason: Option<String>,
        title: Option<String>,
        display_name: Option<String>,
        description: Option<String>,
    ) -> Self {
        self.blocked_path = blocked_path;
        self.decision_reason = decision_reason;
        self.title = title;
        self.display_name = display_name;
        self.description = description;
        self
    }
}

/// The decision a callback returns.
///
/// Wraps the CLI's `PermissionResultAllow` / `PermissionResultDeny` as a
/// single enum with constructor helpers.
#[derive(Debug, Clone)]
pub struct PermissionDecision {
    inner: DecisionKind,
}

#[derive(Debug, Clone)]
enum DecisionKind {
    Allow { updated_input: Option<Value>, updated_permissions: Vec<PermissionUpdate> },
    Deny { reason: String },
}

impl PermissionDecision {
    /// Approve the tool call as-is.
    pub fn allow() -> Self {
        Self { inner: DecisionKind::Allow { updated_input: None, updated_permissions: Vec::new() } }
    }

    /// Approve the tool call with a modified input payload. The `claude`
    /// binary will receive the modified input in place of the model's
    /// original.
    pub fn allow_with_input(updated_input: Value) -> Self {
        Self {
            inner: DecisionKind::Allow {
                updated_input: Some(updated_input),
                updated_permissions: Vec::new(),
            },
        }
    }

    /// Deny the tool call. `reason` is forwarded to the model as feedback.
    pub fn deny(reason: impl Into<String>) -> Self {
        Self { inner: DecisionKind::Deny { reason: reason.into() } }
    }

    /// Attach a list of [`PermissionUpdate`]s to an allow decision. These
    /// are forwarded to the `claude` binary as `updatedPermissions` on the
    /// wire and applied to the session's permission state. No-op on a
    /// deny decision - the CLI's `PermissionResultDeny` has no equivalent
    /// channel.
    pub fn with_updated_permissions(mut self, updates: Vec<PermissionUpdate>) -> Self {
        if let DecisionKind::Allow { updated_permissions, .. } = &mut self.inner {
            *updated_permissions = updates;
        }
        self
    }

    /// True if this is an allow decision.
    pub fn is_allow(&self) -> bool {
        matches!(self.inner, DecisionKind::Allow { .. })
    }

    /// For an allow decision with modified input, returns the modified input.
    pub fn updated_input(&self) -> Option<&Value> {
        match &self.inner {
            DecisionKind::Allow { updated_input, .. } => updated_input.as_ref(),
            DecisionKind::Deny { .. } => None,
        }
    }

    /// Permission updates attached to an allow decision. Empty slice for
    /// deny, or for an allow that carries no updates.
    pub fn updated_permissions(&self) -> &[PermissionUpdate] {
        match &self.inner {
            DecisionKind::Allow { updated_permissions, .. } => updated_permissions,
            DecisionKind::Deny { .. } => &[],
        }
    }

    /// For a deny decision, returns the reason string.
    pub fn reason(&self) -> Option<&str> {
        match &self.inner {
            DecisionKind::Deny { reason } => Some(reason.as_str()),
            DecisionKind::Allow { .. } => None,
        }
    }
}

/// Where a [`PermissionUpdate`] should be persisted. Wire shape:
/// `PermissionUpdateDestination` literal - the same source names
/// [`RuleSource`] carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum PermissionUpdateDestination {
    /// User-level `<config_dir>/settings.json`.
    UserSettings,
    /// Project-level `.claude/settings.json`.
    ProjectSettings,
    /// Project-local `.claude/settings.local.json`.
    LocalSettings,
    /// Session-scoped (in-memory, per-client) - discarded on disconnect.
    Session,
    /// Command-line arguments (`--settings` / `--allowedTools`).
    FlagSettings,
    /// Enterprise managed settings.
    PolicySettings,
    /// A `--allowedTools` / `--disallowedTools` CLI argument.
    CliArg,
    /// Command configuration.
    Command,
    /// The CLI's own tool narrowing (`--tools`).
    ToolsNarrowing,
    /// A per-MCP-server policy.
    McpServerPolicy,
    /// The cloud-session credential guard.
    HostCredential,
}

/// Policy a rule-based [`PermissionUpdate`] applies. Wire shape:
/// `PermissionBehavior` literal.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PermissionBehavior {
    /// Auto-approve matches.
    Allow,
    /// Auto-deny matches.
    Deny,
    /// Prompt on matches.
    Ask,
}

/// One tool-rule entry inside a rule-based [`PermissionUpdate`].
/// Wraps the CLI's `PermissionRuleValue`. Wire uses
/// camelCase (`toolName`, `ruleContent`) per the CLI's `to_dict`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PermissionRuleValue {
    /// Tool the rule targets (e.g. `"Edit"`, `"Bash"`).
    pub tool_name: String,
    /// Optional rule-content pattern (tool-specific). `None` means "any
    /// invocation of this tool".
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rule_content: Option<String>,
}

/// One permission-state mutation attached to an allow decision. Mirrors
/// the CLI's `PermissionUpdate`. Dispatched on `type`.
///
/// `destination` is required on every variant, as the reference schema
/// requires; the `setMode` target is the wire's mode string kept
/// verbatim (the reference accepts `manual` and future mode names).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PermissionUpdate {
    /// Append rules to the active permission set.
    #[serde(rename = "addRules")]
    AddRules {
        /// Rules to add.
        rules: Vec<PermissionRuleValue>,
        /// Policy for matching invocations.
        behavior: PermissionBehavior,
        /// Where to persist.
        destination: PermissionUpdateDestination,
    },
    /// Replace the entire rule set with `rules`.
    #[serde(rename = "replaceRules")]
    ReplaceRules {
        /// Rules to install.
        rules: Vec<PermissionRuleValue>,
        /// Policy for matching invocations.
        behavior: PermissionBehavior,
        /// Where to persist.
        destination: PermissionUpdateDestination,
    },
    /// Remove the listed rules from the active set.
    #[serde(rename = "removeRules")]
    RemoveRules {
        /// Rules to drop.
        rules: Vec<PermissionRuleValue>,
        /// Policy the rules were registered under.
        behavior: PermissionBehavior,
        /// Where to persist the removal.
        destination: PermissionUpdateDestination,
    },
    /// Switch the session's permission mode. `mode` is the wire string
    /// (`"default"`, `"acceptEdits"`, `"plan"`, `"dontAsk"`, `"auto"`,
    /// `"bypassPermissions"`, `"manual"`, ...).
    #[serde(rename = "setMode")]
    SetMode {
        /// Target mode.
        mode: String,
        /// Where to persist.
        destination: PermissionUpdateDestination,
    },
    /// Widen the additional-directories allowlist.
    #[serde(rename = "addDirectories")]
    AddDirectories {
        /// Absolute paths to add.
        directories: Vec<String>,
        /// Where to persist.
        destination: PermissionUpdateDestination,
    },
    /// Shrink the additional-directories allowlist.
    #[serde(rename = "removeDirectories")]
    RemoveDirectories {
        /// Absolute paths to remove.
        directories: Vec<String>,
        /// Where to persist the removal.
        destination: PermissionUpdateDestination,
    },
}

/// Where a matching permission rule came from. Wire shape: the
/// `PermissionRuleSource` string set (`userSettings`, `projectSettings`,
/// `localSettings`, `flagSettings`, `policySettings`, `cliArg`, `command`,
/// `session`, `toolsNarrowing`, `mcpServerPolicy`, `hostCredential`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum RuleSource {
    /// A `--allowedTools` / `--disallowedTools` CLI argument.
    CliArg,
    /// Command configuration.
    Command,
    /// A rule added in the current session.
    Session,
    /// User-level settings.
    UserSettings,
    /// Enterprise managed settings.
    PolicySettings,
    /// Project-level `.claude/settings.json`.
    ProjectSettings,
    /// Project-local `.claude/settings.local.json`.
    LocalSettings,
    /// Command-line settings (`--settings`).
    FlagSettings,
    /// The CLI's own tool narrowing (`--tools`).
    ToolsNarrowing,
    /// A per-MCP-server policy.
    McpServerPolicy,
    /// The cloud-session credential guard.
    HostCredential,
}

impl RuleSource {
    /// The wire string for this source.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::CliArg => "cliArg",
            Self::Command => "command",
            Self::Session => "session",
            Self::UserSettings => "userSettings",
            Self::PolicySettings => "policySettings",
            Self::ProjectSettings => "projectSettings",
            Self::LocalSettings => "localSettings",
            Self::FlagSettings => "flagSettings",
            Self::ToolsNarrowing => "toolsNarrowing",
            Self::McpServerPolicy => "mcpServerPolicy",
            Self::HostCredential => "hostCredential",
        }
    }
}

/// One permission rule as the session holds it: its behavior, where it
/// came from, and its stored spelling.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRule {
    /// The rule's behavior.
    pub behavior: PermissionBehavior,
    /// Where the rule came from.
    pub source: RuleSource,
    /// The stored rule string, verbatim.
    pub raw: String,
}

/// One parsed allow rule: a tool name, an optional specifier, and the
/// source it came from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AllowRule {
    /// The canonical tool name (see [`canonical_tool_name`]).
    pub tool: String,
    /// The optional `Tool(specifier)` content.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub specifier: Option<String>,
    /// Where the rule came from.
    pub source: RuleSource,
}

/// The reference's permission decision behavior.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Behavior {
    /// Auto-approve matches.
    Allow,
    /// Auto-deny matches.
    Deny,
    /// Prompt on matches.
    Ask,
    /// No rule matched.
    Passthrough,
}

/// One decision: a behavior, its message, its reason, and suggested
/// permission updates.
#[derive(Debug, Clone, PartialEq)]
pub struct Decision {
    /// The decision behavior.
    pub behavior: Behavior,
    /// A human-readable message for the decision.
    pub message: String,
    /// Why the decision was made.
    pub reason: DecisionReason,
    /// Suggested permission updates.
    pub suggestions: Vec<Value>,
}

/// A decision's reason. The `Rule` variant carries the matching rule
/// object so a caller can render it.
#[derive(Debug, Clone, PartialEq)]
pub enum DecisionReason {
    /// A permission rule matched.
    Rule(AllowRule),
    /// Any other reason, optionally naming the bash miss kind.
    Other {
        /// The reason text.
        reason: String,
        /// The bash miss kind, when the reference assigns one.
        bash_miss_kind: Option<String>,
    },
    /// A safety check required manual approval.
    SafetyCheck {
        /// The safety-check text.
        reason: String,
        /// Whether a classifier may approve the check.
        classifier_approvable: bool,
        /// The circuit breaker that raised the check, when any.
        circuit_breaker: Option<String>,
    },
    /// The path lies outside the allowed working directories.
    WorkingDir(String),
    /// A compound command's per-part decisions, keyed by the part text.
    SubcommandResults(Vec<(String, Decision)>),
}

/// The rule text's shape before it is normalized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RuleParts<'a> {
    /// A bare tool name.
    Bare,
    /// Malformed parentheses.
    Malformed,
    /// `Tool(raw)` with the raw content between the parens.
    Call {
        /// The unescaped content between the parentheses.
        raw: &'a str,
    },
}

/// A stored rule string parsed into its tool and rule content.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RuleValue {
    /// The canonical tool name.
    pub tool: String,
    /// The unescaped rule content. `None` means a bare rule.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub content: Option<String>,
}

/// The reference's tool-name aliases. A rule and the call it matches are
/// compared under their canonical name.
pub fn canonical_tool_name(name: &str) -> &str {
    match name {
        "Task" => "Agent",
        "KillShell" | "KillBash" => "TaskStop",
        "ListPeers" => "ListAgents",
        "Brief" => "SendUserMessage",
        "ListMcpResources" => "ListMcpResourcesTool",
        "ReadMcpResource" => "ReadMcpResourceTool",
        "ReadMcpResourceDir" => "ReadMcpResourceDirTool",
        other => other,
    }
}

#[cfg(test)]
mod tests_permission_wire {
    use super::*;
    use serde_json::json;

    #[test]
    fn every_destination_serialises_to_its_wire_string() {
        for (destination, wire) in [
            (PermissionUpdateDestination::UserSettings, "userSettings"),
            (PermissionUpdateDestination::ProjectSettings, "projectSettings"),
            (PermissionUpdateDestination::LocalSettings, "localSettings"),
            (PermissionUpdateDestination::Session, "session"),
            (PermissionUpdateDestination::FlagSettings, "flagSettings"),
            (PermissionUpdateDestination::PolicySettings, "policySettings"),
            (PermissionUpdateDestination::CliArg, "cliArg"),
            (PermissionUpdateDestination::Command, "command"),
            (PermissionUpdateDestination::ToolsNarrowing, "toolsNarrowing"),
            (PermissionUpdateDestination::McpServerPolicy, "mcpServerPolicy"),
            (PermissionUpdateDestination::HostCredential, "hostCredential"),
        ] {
            let value = serde_json::to_value(destination).expect("serialize destination");
            assert_eq!(value, json!(wire));
            let back: PermissionUpdateDestination =
                serde_json::from_value(value).expect("deserialize destination");
            assert_eq!(back, destination);
        }
    }

    #[test]
    fn permission_update_requires_its_destination() {
        let missing = json!({
            "type": "addRules",
            "rules": [{"toolName": "Read"}],
            "behavior": "allow"
        });
        assert!(
            serde_json::from_value::<PermissionUpdate>(missing).is_err(),
            "a destination-less update must be rejected, as the reference does"
        );
    }

    #[test]
    fn set_mode_keeps_the_wire_mode_string() {
        let update = PermissionUpdate::SetMode {
            mode: "manual".to_owned(),
            destination: PermissionUpdateDestination::Session,
        };
        let value = serde_json::to_value(&update).expect("serialize setMode");
        assert_eq!(value["mode"], "manual");
        let back: PermissionUpdate = serde_json::from_value(value).expect("deserialize setMode");
        assert_eq!(
            back,
            PermissionUpdate::SetMode {
                mode: "manual".to_owned(),
                destination: PermissionUpdateDestination::Session,
            }
        );
    }

    #[test]
    fn rule_source_values_round_trip() {
        for (source, wire) in [
            (RuleSource::UserSettings, "userSettings"),
            (RuleSource::ProjectSettings, "projectSettings"),
            (RuleSource::LocalSettings, "localSettings"),
            (RuleSource::FlagSettings, "flagSettings"),
            (RuleSource::PolicySettings, "policySettings"),
            (RuleSource::CliArg, "cliArg"),
            (RuleSource::Command, "command"),
            (RuleSource::Session, "session"),
            (RuleSource::ToolsNarrowing, "toolsNarrowing"),
            (RuleSource::McpServerPolicy, "mcpServerPolicy"),
            (RuleSource::HostCredential, "hostCredential"),
        ] {
            assert_eq!(source.as_str(), wire);
            assert_eq!(serde_json::to_value(source).expect("serialize source"), json!(wire));
            let back: RuleSource = serde_json::from_value(json!(wire)).expect("deserialize source");
            assert_eq!(back, source);
        }
    }

    #[test]
    fn session_rule_and_allow_rule_round_trip() {
        let session = SessionRule {
            behavior: PermissionBehavior::Deny,
            source: RuleSource::FlagSettings,
            raw: "Bash(rm:*)".to_owned(),
        };
        let value = serde_json::to_value(&session).expect("serialize session rule");
        let back: SessionRule = serde_json::from_value(value).expect("deserialize session rule");
        assert_eq!(back, session);

        let allow = AllowRule {
            tool: "Bash".to_owned(),
            specifier: Some("git push:*".to_owned()),
            source: RuleSource::CliArg,
        };
        let value = serde_json::to_value(&allow).expect("serialize allow rule");
        assert_eq!(value["tool"], "Bash");
        assert_eq!(value["specifier"], "git push:*");
        assert_eq!(value["source"], "cliArg");
        let back: AllowRule = serde_json::from_value(value).expect("deserialize allow rule");
        assert_eq!(back, allow);
    }

    #[test]
    fn canonical_tool_names_map_aliases_to_their_canonical_spelling() {
        assert_eq!(canonical_tool_name("Task"), "Agent");
        assert_eq!(canonical_tool_name("KillShell"), "TaskStop");
        assert_eq!(canonical_tool_name("Read"), "Read");
    }

    #[test]
    fn rule_value_and_parts_carry_the_canonical_shape() {
        let value = RuleValue { tool: "Bash".to_owned(), content: Some("git push:*".to_owned()) };
        let raw = "git push:*";
        let parts = RuleParts::Call { raw };
        assert_eq!(parts, RuleParts::Call { raw: "git push:*" });
        let wire = serde_json::to_value(&value).expect("serialize rule value");
        assert_eq!(wire, json!({"tool": "Bash", "content": "git push:*"}));
        let back: RuleValue = serde_json::from_value(wire).expect("deserialize rule value");
        assert_eq!(back, value);
    }
}
