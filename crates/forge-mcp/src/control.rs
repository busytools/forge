//! The MCP client's control-plane surface: the `McpHost` tool catalogue and
//! prompt resolution, the `mcp_call` control entry points, the staged
//! `mcp_call` envelope's module hookup, the display metadata a tool reports,
//! and the `headersHelper` runner behind a remote server's connect.

pub mod staged;

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::OnceLock;
use std::time::Duration;

use forge_primitives::control::McpServerAttribution;
use serde_json::{Value, json};
use tokio::io::AsyncReadExt as _;

use crate::call::{
    CallActivity, StagedStopSignal, cancelled_message, run_mcp_tool_call, tool_call_timeout_ms,
    tool_timeout_sentence,
};
use crate::client::{
    Client, InputRequiredError, lock_client_until, request_full_with_input_required,
};
use crate::config::{
    DeferredToolsOwner, HeadersHelper, McpHost, McpPolicy, ProjectMcpFilters,
    command_user_invocable, configured_known_entry, connect_budget, hidden_from_model,
    millis_duration,
};
pub(crate) use crate::control::staged::*;
use crate::elicitation::{
    URL_ELICITATION_REQUIRED, UrlElicitationDialog, call_with_url_elicitation_retry,
    control_declined_message, control_required_message,
};
use crate::host::{AbortHandle, Host};
use crate::skills::McpSkill;
use crate::support::{
    DeepJson, ParseFailure, clone_deep, credential_url, drop_deep, js_truthy, json_text,
    parse_json_checked,
};
use crate::tools::wire_name;
use crate::transport::stdio::{
    GroupGuard, PROMPT_REQUEST_TIMEOUT, PromptTransport, ToolCallError, kill_helper_group,
    prompt_connection_sentence, prompt_request_failure_sentence, prompt_result_failure,
    read_control_resource_result, signal_group, validate_tool_call_result,
};
use crate::transport::{
    ConnectionStatus, McpPromptCommand, McpServer, Transport, report_json_parser_unavailable,
    report_json_too_deep,
};

/// The `mcp_call` control request's failure: the message the control error
/// answers, the JSON-RPC code and data when a tool-call error carried them,
/// and whether the text is the reference's URL-elicitation message (which
/// the dispatcher sends without the generic 2000-unit truncation).
#[derive(Debug, Clone)]
pub struct ControlCallError {
    message: String,
    code: Option<i64>,
    data: Option<Value>,
    url_elicitation: bool,
}

impl ControlCallError {
    fn from_message(message: impl Into<String>) -> Self {
        Self { message: message.into(), code: None, data: None, url_elicitation: false }
    }

    fn from_tool_call(error: ToolCallError) -> Self {
        Self { message: error.message, code: error.code, data: error.data, url_elicitation: false }
    }

    pub fn url_elicitation(message: String) -> Self {
        Self { message, code: None, data: None, url_elicitation: true }
    }

    /// The error message the control error answers.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The JSON-RPC error code when a tool-call error carried one.
    pub fn code(&self) -> Option<i64> {
        self.code
    }

    /// The JSON-RPC error data when a tool-call error carried it.
    pub fn data(&self) -> Option<&Value> {
        self.data.as_ref()
    }

    pub fn is_url_elicitation(&self) -> bool {
        self.url_elicitation
    }
}

impl std::fmt::Display for ControlCallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ControlCallError {}

/// One connection lookup for a control call, tri-stated so the caller can
/// order the abort check against the not-connected sentence: a connected
/// client, a row still connecting, or a name with no connection at all.
pub(crate) enum ControlClientLookup {
    Connected(std::sync::Arc<tokio::sync::Mutex<Client>>),
    Connecting,
    NotConnected(String),
}

impl McpHost {
    /// The server component of an `mcp__<server>__<tool>` name. A plugin
    /// server is named `plugin:<plugin>:<server>`, and the reference's wire
    /// name maps every character outside `[A-Za-z0-9_-]` to `_` (measured:
    /// `mcp__plugin_mcp-plugin_plug__plugin_tool`).
    pub fn tool_server_name(server: &str) -> String {
        wire_name(server)
    }

    /// Whether a registered server answers to `name`: its own name, or the
    /// server component a wire tool name carries (a plugin server's
    /// `plugin:<plugin>:<server>` reaches the wire as `plugin_<plugin>_<server>`).
    pub(crate) fn server_answers_to(entry_name: &str, name: &str) -> bool {
        entry_name == name || Self::tool_server_name(entry_name) == name
    }

    /// The raw tool name behind a wire tool component: the caller advertises
    /// `wire_name(tool)` and calls the server with the listing's own name.
    fn registered_tool_name<'a>(entry: &'a McpServer, wire_tool: &str) -> Option<&'a str> {
        entry.tools.iter().find_map(|tool| {
            let raw = tool.get("name").and_then(Value::as_str)?;
            (wire_name(raw) == wire_tool).then_some(raw)
        })
    }

    /// The registered server name behind a wire tool name's server component,
    /// as the reference's `mcpInfo.serverName` carries it: the row's own name,
    /// not the normalized form the wire uses.
    pub fn registered_name(&self, wire: &str) -> Option<String> {
        self.read_servers()
            .iter()
            .find(|entry| Self::server_answers_to(&entry.name, wire))
            .map(|entry| entry.name.clone())
    }

    /// The registered server name and the listing's own tool name behind one
    /// wire tool name, as the reference's `mcpInfo` carries both: the wire
    /// form normalizes either part, the attribution does not.
    pub fn registered_tool(&self, wire_server: &str, wire_tool: &str) -> Option<(String, String)> {
        let servers = self.read_servers();
        let entry =
            servers.iter().find(|entry| Self::server_answers_to(&entry.name, wire_server))?;
        let tool = Self::registered_tool_name(entry, wire_tool)?;
        Some((entry.name.clone(), tool.to_owned()))
    }

    /// The connected servers' prompt commands, in configuration order (the
    /// prompt-command half of `reload_skills`).
    pub fn prompt_commands(&self) -> Vec<Value> {
        self.read_servers()
            .iter()
            .filter(|server| server.status == ConnectionStatus::Connected)
            .flat_map(|server| server.commands.iter().map(clone_deep))
            .collect()
    }

    /// The connected servers' prompt command names as the typed slash
    /// surface and `init.slash_commands` carry them: the reference's command
    /// filter drops a row declaring `userInvocable: false` while the Skill
    /// tool still resolves it through `mcp_skill`.
    pub fn prompt_command_names(&self) -> Vec<String> {
        self.prompt_commands()
            .into_iter()
            .filter(command_user_invocable)
            .filter_map(|command| command["name"].as_str().map(str::to_owned))
            .collect()
    }

    /// A host with one connected server carrying `commands`, for the tool
    /// tests that resolve an MCP-sourced skill without a transport.
    #[cfg(any(test, feature = "testing"))]
    pub fn with_commands_for_test(host: Host, server: &str, commands: Vec<Value>) -> Self {
        let entry = McpServer {
            name: server.to_owned(),
            source: "dynamic",
            status: ConnectionStatus::Connected,
            tools: Vec::new(),
            commands,
            resource_rows: None,
            instructions: None,
            resources: false,
            transport: Transport::Stdio {
                command: String::new(),
                args: Vec::new(),
                env: BTreeMap::new(),
            },
            client: None,
            error: None,
            error_code: None,
            server_info: None,
            dynamic_config: None,
            equality_config: None,
            display_name: None,
            icon_url: None,
            config_type: None,
            capabilities: json!({}),
            protocol_version: None,
        };
        let host = Self::new(host);
        host.servers.write().unwrap_or_else(std::sync::PoisonError::into_inner).push(entry);
        host
    }

    /// Resolves a user-typed command against the connected servers, the way
    /// the reference's command registry does: an MCP prompt command named
    /// `mcp__<server>__<prompt>`, or an MCP-sourced skill named
    /// `<server>:<skill>` (a `user-invocable: false` skill resolves to
    /// `None`, as the reference's command filter omits it from the command
    /// tables). `None` for a name no connected server produced.
    pub fn prompt_command(&self, name: &str) -> Option<McpPromptCommand> {
        let servers = self.read_servers();
        for server in servers.iter().filter(|server| server.status == ConnectionStatus::Connected) {
            if let Some(command) = server.commands.iter().find(|command| {
                command["name"].as_str() == Some(name)
                    && command["markdownContent"].is_string()
                    && command_user_invocable(command)
            }) {
                return Some(McpPromptCommand {
                    server: server.name.clone(),
                    prompt: name.to_owned(),
                    name: name.to_owned(),
                    arguments: command["arguments"].as_array().cloned().unwrap_or_default(),
                    is_skill: true,
                });
            }
            let prefix = format!("mcp__{}__", Self::tool_server_name(&server.name));
            let Some(prompt) = name.strip_prefix(&prefix) else {
                continue;
            };
            let Some(command) = server.commands.iter().find(|command| {
                command["name"].as_str() == Some(name) && command_user_invocable(command)
            }) else {
                continue;
            };
            if command["markdownContent"].is_string() {
                continue;
            }
            return Some(McpPromptCommand {
                server: server.name.clone(),
                prompt: prompt.to_owned(),
                name: name.to_owned(),
                arguments: command["arguments"].as_array().cloned().unwrap_or_default(),
                is_skill: false,
            });
        }
        None
    }

    /// The connected server's MCP-sourced skill row named `<server>:<skill>`,
    /// as the Skill tool resolves it.
    pub fn mcp_skill(&self, name: &str) -> Option<McpSkill> {
        self.read_servers()
            .iter()
            .filter(|server| server.status == ConnectionStatus::Connected)
            .find_map(|server| {
                server
                    .commands
                    .iter()
                    .find(|row| {
                        row["name"].as_str() == Some(name) && row["markdownContent"].is_string()
                    })
                    .map(McpSkill::from_row)
            })
    }

    /// The reference's `getPromptForCommand` over an MCP-sourced skill row
    /// named `<server>:<skill>`: the resource-root preamble and the stored
    /// SKILL.md body rendered with the raw typed argument string the command
    /// was invoked with (the reference's command hands `getPromptForCommand`
    /// the unparsed slash args; the positional map is the prompt row's path).
    pub fn get_skill_prompt(
        &self,
        server: &str,
        prompt: &str,
        args: &str,
    ) -> Result<Vec<Value>, String> {
        let servers = self.read_servers();
        let row = servers
            .iter()
            .find(|entry| entry.name == server && entry.status == ConnectionStatus::Connected)
            .and_then(|entry| {
                entry.commands.iter().find(|row| {
                    row["name"].as_str() == Some(prompt) && row["markdownContent"].is_string()
                })
            });
        let Some(row) = row else {
            return Err(Self::server_not_found_sentence(&servers, server));
        };
        let skill = McpSkill::from_row(row);
        Ok(vec![json!({
            "role": "user",
            "content": [{"type": "text", "text": skill.render_prompt(args)}],
        })])
    }

    /// `prompts/get` for a user-typed prompt command (the reference's
    /// `getPromptForCommand`): the server's messages, or the error sentence.
    /// A JSON-RPC error answer carries the reference's `ProtocolError: `
    /// prefix (the reference SDK rejects a JSON-RPC error response with
    /// its ProtocolError class, whose `String(error)` the local-command row
    /// renders). A transport failure carries the reference SDK's own error
    /// class (`SdkError` for a closed connection, `SdkHttpError` for a
    /// streamable HTTP POST failure, `Error` for the legacy SSE POST failure),
    /// each `prompts/get` request round is bounded by the reference SDK's
    /// 60 s default timeout, and an unconnected server answers the connection
    /// resolver's TelemetrySafeError sentence. A modern-era `input_required`
    /// result is fulfilled through the server-request handlers and the request
    /// re-sent with `inputResponses`/`requestState` (up to 10 re-sends), each
    /// round under its own timeout while handler waits stay untimed; embedded
    /// elicitations read the MCP elicitation context, so a caller must have
    /// called [`crate::elicitation::install_elicitation_context`] first or
    /// they answer `cancel`.
    /// On a modern-era connection the final result decodes `resultType`
    /// before the reference's `GetPromptResultSchema` (a missing, non-string
    /// or unsupported `resultType` answers the decodeResult sentence);
    /// otherwise the legacy schema applies. An invalid result answers the
    /// reference SDK's
    /// `SdkError: Invalid result for prompts/get: <zod issues>` sentence (or
    /// the decodeResult sentence).
    pub async fn get_prompt(
        &self,
        server: &str,
        prompt: &str,
        arguments: Value,
    ) -> Result<Vec<Value>, String> {
        let (client, status) = {
            let servers = self.read_servers();
            let status =
                servers.iter().find(|entry| entry.name == server).map(|entry| entry.status);
            let client = servers
                .iter()
                .find(|entry| entry.name == server && entry.status == ConnectionStatus::Connected)
                .and_then(|entry| entry.client.clone());
            (client, status)
        };
        let Some(client) = client else {
            return Err(prompt_connection_sentence(server, status));
        };
        let (transport, modern) = {
            let deadline = tokio::time::Instant::now() + PROMPT_REQUEST_TIMEOUT;
            let guard =
                lock_client_until(&client, deadline).await.map_err(|error| match error {
                    InputRequiredError::Timeout => "SdkError: Request timed out".to_owned(),
                    other => format!("SdkError: {}", other.into_message()),
                })?;
            (PromptTransport::of(&guard), guard.modern_protocol())
        };
        let params = Some(json!({"name": prompt, "arguments": arguments}));
        let response = request_full_with_input_required(
            &self.host,
            &client,
            server,
            "prompts/get",
            params,
            PROMPT_REQUEST_TIMEOUT,
        )
        .await
        .map_err(|error| match error {
            InputRequiredError::Request(message) => {
                prompt_request_failure_sentence(transport, message)
            }
            InputRequiredError::Timeout => "SdkError: Request timed out".to_owned(),
            InputRequiredError::Protocol(message) => format!("ProtocolError: {message}"),
            other => format!("SdkError: {}", other.into_message()),
        })?;
        if let Some(error) = response.get("error") {
            let message = error
                .get("message")
                .and_then(Value::as_str)
                .map_or_else(|| json_text(error), str::to_owned);
            return Err(format!("ProtocolError: {message}"));
        }
        let result = response.get("result").cloned().unwrap_or(Value::Null);
        if let Some(message) = prompt_result_failure(&result, modern) {
            // The reference SDK's SdkError(INVALID_RESULT) message embeds the pretty-printed
            // zod issues; the local-command row stringifies it.
            return Err(format!("SdkError: {message}"));
        }
        Ok(result.get("messages").and_then(Value::as_array).cloned().unwrap_or_default())
    }

    /// The full tool catalogue the init event lists: every connected server's
    /// tools, eager and deferred together, sorted by name. A description
    /// longer than `CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH` (read through the
    /// reference's integer schema, defaulting to 2048) is cut to its first N
    /// UTF-16 units plus `… [truncated]`; the API request's own `tools` array
    /// carries the same cut entry (measured 2026-12-03: N=1 renders
    /// `e… [truncated]` on both surfaces; the 2026-11-28 reading that the
    /// request kept the full description is superseded; measured 2026-12-13:
    /// the reference counts and slices UTF-16 units, not code points, so three
    /// astral characters under N=4 render `😀😀… [truncated]` on both, and its
    /// getter defaults to 2048, so an unset or rejected value still caps a
    /// long description).
    pub fn tool_schemas(&self) -> Vec<Value> {
        let (mut eager, deferred) = self.tool_schemas_for_search();
        eager.extend(deferred);
        eager.sort_by(|left, right| {
            left["name"]
                .as_str()
                .unwrap_or_default()
                .cmp(right["name"].as_str().unwrap_or_default())
        });
        eager
    }

    /// The connected servers' tools the request wire carries undeferred: the
    /// `alwaysLoad` servers' schemas, sorted by name. The prompt snapshot
    /// records these MCP entries and none of the deferred ones, even when a
    /// fetched deferred tool rides the wire with `defer_loading` (measured on
    /// 2.1.280, deferral-on 2026-12-28: the closing snapshot lists the wire's
    /// undeferred tools, with server provenance for the MCP ones).
    pub fn eager_tool_schemas(&self) -> Vec<Value> {
        self.tool_schemas_for_search().0
    }

    /// The connected servers' tool schemas split for tool search:
    /// `(eager, deferred)`. A server that does not set `alwaysLoad === true`
    /// defers its tools; a server with the config keeps them eager. A tool's
    /// own `_meta` is not read.
    pub fn tool_schemas_for_search(&self) -> (Vec<Value>, Vec<Value>) {
        let mut eager = Vec::new();
        let mut deferred = Vec::new();
        for server in self.read_servers().iter() {
            if !self.serves_advertised_tools(server) {
                continue;
            }
            let defer = !self.server_always_load(&server.name);
            for tool in &server.tools {
                let Some(name) = tool.get("name").and_then(Value::as_str) else {
                    continue;
                };
                if hidden_from_model(tool.get("_meta")) {
                    continue;
                }
                let advertised =
                    format!("mcp__{}__{}", Self::tool_server_name(&server.name), wire_name(name));
                let schema = json!({
                    "name": advertised,
                    "description": tool.get("description").and_then(Value::as_str).unwrap_or(""),
                    "input_schema": tool.get("inputSchema").cloned().unwrap_or_else(|| json!({})),
                });
                if defer {
                    deferred.push(schema);
                } else {
                    eager.push(schema);
                }
            }
        }
        let max = self.description_cap();
        for schemas in [&mut eager, &mut deferred] {
            schemas.sort_by(|left, right| {
                left["name"]
                    .as_str()
                    .unwrap_or_default()
                    .cmp(right["name"].as_str().unwrap_or_default())
            });
            for schema in schemas.iter_mut() {
                let Some(description) = schema["description"].as_str().map(str::to_owned) else {
                    continue;
                };
                // The reference measures and slices UTF-16 units (`length` and
                // `slice`), and its slice drops a trailing high surrogate rather
                // than leave a surrogate pair cut in half.
                let units: Vec<u16> = description.encode_utf16().collect();
                if units.len() > max {
                    let mut kept = &units[..max];
                    if kept.last().is_some_and(|unit| (0xD800..=0xDBFF).contains(unit)) {
                        kept = &kept[..kept.len() - 1];
                    }
                    let kept = String::from_utf16(kept).unwrap_or_default();
                    schema["description"] = json!(format!("{kept}… [truncated]"));
                }
            }
        }
        (eager, deferred)
    }

    /// The raw JSON `inputSchema` of one advertised MCP tool, for the
    /// streamed-input repair's JSON-schema branch.
    pub fn tool_input_json_schema(&self, wire: &str) -> Option<Value> {
        let (server_name, raw_tool) = self.advertised_tool(wire)?;
        let servers = self.read_servers();
        let server = servers.iter().find(|entry| entry.name == server_name)?;
        let tool = server
            .tools
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some(raw_tool.as_str()))?;
        tool.get("inputSchema").cloned()
    }

    /// The tool's `_meta["anthropic/maxResultSizeChars"]` when it is a finite
    /// positive number, which the persist wrapper caps at 500000.
    pub fn tool_max_result_size_chars(&self, wire: &str) -> Option<f64> {
        let (server_name, raw_tool) = self.advertised_tool(wire)?;
        let servers = self.read_servers();
        let server = servers.iter().find(|entry| entry.name == server_name)?;
        let tool = server
            .tools
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some(raw_tool.as_str()))?;
        let value = tool
            .get("_meta")
            .and_then(|meta| meta.get("anthropic/maxResultSizeChars"))
            .and_then(Value::as_f64)?;
        (value.is_finite() && value > 0.0).then_some(value)
    }

    /// Whether the named server's config sets `alwaysLoad === true`.
    fn server_always_load(&self, name: &str) -> bool {
        self.required_servers.read().is_ok_and(|names| names.contains(name))
    }

    /// `CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH` as the reference's integer
    /// schema reads it: the trimmed text is an optional sign and ASCII digits
    /// only, a finite number at least 1; anything else takes the 2048 default
    /// (measured 2026-12-13: an unset variable and `"0"` both fall back to
    /// 2048, while `" 4"` and `"+4"` read as 4).
    fn description_cap(&self) -> usize {
        const DEFAULT: usize = 2048;
        let Some(raw) = self.host.settings().env_value("CLAUDE_CODE_MAX_MCP_DESCRIPTION_LENGTH")
        else {
            return DEFAULT;
        };
        let trimmed = raw.trim();
        let digits =
            trimmed.strip_prefix('+').or_else(|| trimmed.strip_prefix('-')).unwrap_or(trimmed);
        if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
            return DEFAULT;
        }
        // The reference parses the digits with `Number`, so an enormous value
        // is finite there up to f64's range and only then falls back.
        let Ok(number) = trimmed.parse::<f64>() else {
            return DEFAULT;
        };
        if !number.is_finite() || number < 1.0 {
            return DEFAULT;
        }
        // `digits` passed the digit check, so a parse failure here is a value
        // past u128, which is a cap no description can reach; that is what the
        // reference's Number means for it too.
        digits
            .parse::<u128>()
            .ok()
            .and_then(|value| usize::try_from(value).ok())
            .unwrap_or(usize::MAX)
    }

    /// Drops the tools a deny rule removes; the reference filters them out of
    /// the advertised set rather than refusing the call. Removed entries are
    /// released iteratively, since a server-supplied schema may nest deeply.
    pub fn retain_tools(&self, keep: impl Fn(&str) -> bool) {
        for server in self.write_servers().iter_mut() {
            let name = server.name.clone();
            let mut kept = Vec::with_capacity(server.tools.len());
            for tool in std::mem::take(&mut server.tools) {
                let advertised = tool.get("name").and_then(Value::as_str).map(|tool_name| {
                    format!("mcp__{}__{}", Self::tool_server_name(&name), wire_name(tool_name))
                });
                if advertised.is_some_and(|advertised| keep(&advertised)) {
                    kept.push(tool);
                } else {
                    drop_deep(tool);
                }
            }
            server.tools = kept;
        }
    }

    /// Whether a full `mcp__<server>__<tool>` name names a tool a connected
    /// server advertises.
    pub fn has_tool(&self, full_name: &str) -> bool {
        let Some((server, tool)) = Self::split_tool_name(full_name) else {
            return false;
        };
        self.read_servers().iter().any(|entry| {
            Self::server_answers_to(&entry.name, server)
                && self.serves_advertised_tools(entry)
                && Self::registered_tool_name(entry, tool).is_some()
        })
    }

    /// The prefixed `mcp__<server>__<tool>` rule name one tool carries.
    pub fn rule_tool_name(&self, server: &str, tool: &str) -> String {
        format!("mcp__{}__{}", Self::tool_server_name(server), wire_name(tool))
    }

    /// The names the turn advertises.
    pub fn tool_names(&self) -> Vec<String> {
        self.tool_schemas()
            .iter()
            .filter_map(|tool| tool["name"].as_str().map(str::to_owned))
            .collect()
    }

    /// The connected MCP tool names the init catalogue carries: every
    /// connected server's tools are listed at init, whether the server defers
    /// them off the wire or sets `alwaysLoad` (measured on 2.1.280 under
    /// deferral-on 2026-12-28: a connected `--mcp-config` or alwaysLoad
    /// server's tool is in the init list, while a pending server's tool is
    /// absent because its connect has not listed tools yet).
    pub fn init_tool_names(&self) -> Vec<String> {
        self.tool_names()
    }

    /// The connected servers' tools in declaration order: the reference joins
    /// this raw list in its not-found sentence.
    pub fn declared_tool_names(&self) -> Vec<String> {
        let servers = self.read_servers();
        let mut names = Vec::new();
        for server in servers.iter().filter(|server| self.serves_advertised_tools(server)) {
            for tool in &server.tools {
                if let Some(tool) = tool.get("name").and_then(Value::as_str) {
                    names.push(format!("mcp__{}__{tool}", Self::tool_server_name(&server.name)));
                }
            }
        }
        names
    }

    /// Splits `mcp__<server>__<tool>`.
    pub fn split_tool_name(name: &str) -> Option<(&str, &str)> {
        let rest = name.strip_prefix("mcp__")?;
        let (server, tool) = rest.split_once("__")?;
        (!server.is_empty() && !tool.is_empty()).then_some((server, tool))
    }

    /// The connected server and the listing's own tool name behind an
    /// advertised tool name: the `mcp__<server>__<tool>` wire form. `None`
    /// when the name is not part of any server's advertised set.
    fn advertised_tool(&self, wire: &str) -> Option<(String, String)> {
        let (server_part, tool_name) = Self::split_tool_name(wire)?;
        let servers = self.read_servers();
        let entry = servers.iter().find(|entry| {
            self.serves_advertised_tools(entry)
                && Self::tool_server_name(&entry.name) == server_part
        })?;
        let raw = Self::registered_tool_name(entry, tool_name)?;
        Some((entry.name.clone(), raw.to_owned()))
    }

    /// The `mcpInfo` display fields `tool_use_meta` reports for one wire tool
    /// name: `None` when no connected server advertises that name, and the
    /// readable-name transform alone applies.
    pub fn tool_display(&self, wire: &str) -> Option<ToolDisplay> {
        let (server_name, raw_tool) = self.advertised_tool(wire)?;
        let servers = self.read_servers();
        let server = servers.iter().find(|entry| entry.name == server_name)?;
        let tool = server
            .tools
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some(raw_tool.as_str()))?;
        let title = tool
            .get("annotations")
            .and_then(|annotations| annotations.get("title"))
            .and_then(Value::as_str)
            .map(collapse_spaces)
            .filter(|title| !title.is_empty());
        let server_display_name = server
            .display_name
            .as_ref()
            .filter(|value| js_truthy(value))
            .cloned()
            .or_else(|| {
                server
                    .server_info
                    .as_ref()
                    .and_then(|info| info.get("name"))
                    .and_then(Value::as_str)
                    .map(display_text)
                    .filter(|name| !name.is_empty())
                    .map(Value::String)
            })
            .or_else(|| Some(Value::String(server.name.clone())));
        let icon_url = server.icon_url.as_ref().filter(|value| js_truthy(value)).cloned();
        Some(ToolDisplay { title, server_display_name, icon_url })
    }

    /// The tool's `annotations.readOnlyHint`, the reference's concurrency
    /// safety gate for an MCP call (measured 2026-12-13):
    /// true only when a connected server lists the tool with an explicit
    /// `readOnlyHint: true`.
    pub fn tool_read_only(&self, wire: &str) -> bool {
        let Some((server_name, raw_tool)) = self.advertised_tool(wire) else {
            return false;
        };
        let servers = self.read_servers();
        let Some(server) = servers.iter().find(|entry| entry.name == server_name) else {
            return false;
        };
        server
            .tools
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some(raw_tool.as_str()))
            .and_then(|tool| tool.get("annotations"))
            .and_then(|annotations| annotations.get("readOnlyHint"))
            .and_then(Value::as_bool)
            == Some(true)
    }

    /// Whether the tool's `_meta["anthropic/requiresUserInteraction"]` is
    /// literally `true`: the tool's approval card is its own user-interaction
    /// surface, so the call always asks and never offers a persistent allow
    /// rule.
    pub fn tool_requires_user_interaction(&self, wire: &str) -> bool {
        let Some((server_name, raw_tool)) = self.advertised_tool(wire) else {
            return false;
        };
        let servers = self.read_servers();
        let Some(server) = servers.iter().find(|entry| entry.name == server_name) else {
            return false;
        };
        server
            .tools
            .iter()
            .find(|tool| tool.get("name").and_then(Value::as_str) == Some(raw_tool.as_str()))
            .and_then(|tool| tool.get("_meta"))
            .and_then(|meta| meta.get("anthropic/requiresUserInteraction"))
            .and_then(Value::as_bool)
            == Some(true)
    }

    /// The `mcp_server` attribution a tool hook input carries for one wire
    /// tool name: the reference reads it off the tool's `mcpInfo`, which is
    /// the registering server's name and source, and a name no
    /// connected server advertises carries none (measured 2026-11-30: a
    /// PreToolUse hook on `mcp__probe__echo` carries
    /// `{"name":"probe","source":"dynamic"}` for a `--mcp-config` server and
    /// `{"name":"probe","source":"project"}` for a project `.mcp.json` one).
    pub fn tool_hook_attribution(&self, wire: &str) -> Option<Value> {
        let (server_name, _) = self.advertised_tool(wire)?;
        let servers = self.read_servers();
        let server = servers.iter().find(|entry| entry.name == server_name)?;
        serde_json::to_value(McpServerAttribution {
            name: server.name.clone(),
            source: server.source.to_owned(),
        })
        .ok()
    }

    /// Calls one tool as the model issued it: the server's result, a
    /// synthesized declined result (see below), or the error text. The
    /// reference wraps only the model-facing tool call with the trailing
    /// XML-tag strip, so the strip runs here on every transport - never for a
    /// hook (`mcp_tool`) or the permission-prompt tool, which call the MCP
    /// client directly and use [`Self::call_verbatim`].
    ///
    /// On a `-32042` MCP error it runs the reference's URL-elicitation retry
    /// loop: it validates `data.elicitations` against the URL params
    /// schema and, for each valid entry, runs the `Elicitation` hook before
    /// any dialog; with no hook answer it opens the host `elicitation`
    /// URL-mode control dialog and runs the `ElicitationResult` hook over the
    /// answer. When every entry is accepted it retries the call, capped at 3
    /// retries (4 calls).
    ///
    /// A non-accept answer returns a synthesized declined result object,
    /// `{"content": <sentence string>, "urlElicitationDeclined": {"url":
    /// <url>}, "isError": true}` whose `content` is a plain JSON string (not a
    /// content-block array) and whose `isError` is an internal marker: the
    /// model-facing caller turns the declined result into a successful tool
    /// result, so a caller must not treat it as a server tool failure. No
    /// valid elicitations, the retry cap, or any other error returns the
    /// original error text. [`Self::call_verbatim`] remains the direct call
    /// with no URL-elicitation retry, for hooks and the permission-prompt
    /// tool.
    pub async fn call(
        &self,
        server: &str,
        tool: &str,
        arguments: &Value,
        tool_use_id: &str,
    ) -> Result<Value, String> {
        self.call_for_owner(server, tool, arguments, tool_use_id, None).await
    }

    /// [`Self::call`] stamped with the turn that owns the call: a
    /// `notifications/tools/list_changed` notice the call's POST response
    /// stream carries queues under `owner` for that turn's release.
    pub async fn call_for_owner(
        &self,
        server: &str,
        tool: &str,
        arguments: &Value,
        tool_use_id: &str,
        owner: Option<DeferredToolsOwner>,
    ) -> Result<Value, String> {
        let arguments = call_arguments(arguments, true, mcp_trailing_xml_strip_enabled(&self.host));
        self.send_tool_call(server, tool, &arguments, tool_use_id, true, owner).await
    }

    /// Calls one tool verbatim: no model-facing argument transform, so a
    /// hook's `mcp_tool` input and the permission-prompt tool's arguments
    /// reach the server exactly as constructed even with the strip gate on.
    pub async fn call_verbatim(
        &self,
        server: &str,
        tool: &str,
        arguments: &Value,
        tool_use_id: &str,
    ) -> Result<Value, String> {
        let arguments = call_arguments(arguments, false, false);
        self.send_tool_call(server, tool, &arguments, tool_use_id, false, None).await
    }

    async fn send_tool_call(
        &self,
        server: &str,
        tool: &str,
        arguments: &DeepJson,
        tool_use_id: &str,
        url_elicitation_retry: bool,
        owner: Option<DeferredToolsOwner>,
    ) -> Result<Value, String> {
        let redial = {
            let servers = self.read_servers();
            let Some(entry) =
                servers.iter().find(|entry| Self::server_answers_to(&entry.name, server))
            else {
                return Err(format!("No such server: {server}"));
            };
            if entry.client.is_none()
                && entry.status == ConnectionStatus::Disabled
                && self.is_dynamic_set(&entry.name)
            {
                Some(entry.name.clone())
            } else {
                None
            }
        };
        if let Some(entry_name) = redial {
            let agent =
                self.user_agent.read().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            if let Err(sentence) = self.reconnect(&entry_name, &agent).await {
                return Err(format!("MCP server \"{entry_name}\" is not connected: {sentence}"));
            }
        }
        let (client, raw_tool, server_name, transport) = {
            let servers = self.read_servers();
            let Some(server) =
                servers.iter().find(|entry| Self::server_answers_to(&entry.name, server))
            else {
                return Err(format!("No such server: {server}"));
            };
            let Some(client) = &server.client else {
                return Err(format!("{} is not connected", server.name));
            };
            // The model calls the advertised wire name; the server is sent
            // the listing's own name (measured 2026-12-02: `dot.tool` is
            // advertised as `dot_tool` and called as `dot.tool`).
            let raw_tool = Self::registered_tool_name(server, tool).map(str::to_owned);
            (client.clone(), raw_tool, server.name.clone(), server.transport.clone())
        };
        let server_timeout = self.server_config_timeout(&server_name);
        let called_tool = raw_tool.clone().unwrap_or_else(|| tool.to_owned());
        let arguments = arguments.clone();
        let tool_use_id = tool_use_id.to_owned();
        let host = self.host.clone();
        let single_call = {
            let client = std::sync::Arc::clone(&client);
            let raw_tool = raw_tool.clone();
            let arguments = arguments.clone();
            let server_name = server_name.clone();
            let called_tool = called_tool.clone();
            let tool_use_id = tool_use_id.clone();
            let transport = transport.clone();
            move || {
                let host = host.clone();
                let client = std::sync::Arc::clone(&client);
                let raw_tool = raw_tool.clone();
                let arguments = arguments.clone();
                let server_name = server_name.clone();
                let called_tool = called_tool.clone();
                let tool_use_id = tool_use_id.clone();
                let transport = transport.clone();
                let request_tool = raw_tool.clone().unwrap_or_else(|| called_tool.clone());
                async move {
                    let activity = {
                        let timeout_ms = tool_call_timeout_ms(&host, server_timeout);
                        let deadline = tokio::time::Instant::now() + millis_duration(timeout_ms);
                        let guard = match tokio::time::timeout_at(deadline, client.lock()).await {
                            Ok(guard) => guard,
                            Err(_) => {
                                return Err(ToolCallError::message(tool_timeout_sentence(
                                    &server_name,
                                    &called_tool,
                                    timeout_ms,
                                )));
                            }
                        };
                        let activity = CallActivity::new(guard.connection_activity());
                        if let Some(owner) = owner {
                            activity.set_notice_owner(owner);
                        }
                        activity
                    };
                    let call_server = server_name.clone();
                    let call_host = host.clone();
                    let result = run_mcp_tool_call(
                        &host,
                        &server_name,
                        &called_tool,
                        &transport,
                        server_timeout,
                        std::sync::Arc::clone(&activity),
                        None,
                        async move {
                            Client::call_tool_recovering(
                                call_host,
                                &client,
                                &call_server,
                                &request_tool,
                                arguments.value(),
                                Some(&tool_use_id),
                                activity,
                            )
                            .await
                        },
                    )
                    .await?;
                    validate_tool_call_result(&server_name, result).map_err(ToolCallError::message)
                }
            }
        };
        let result = if url_elicitation_retry {
            call_with_url_elicitation_retry(
                &self.host,
                &server_name,
                &called_tool,
                UrlElicitationDialog::Host,
                None,
                single_call,
            )
            .await
        } else {
            single_call().await
        }
        .map_err(ToolCallError::into_message)?;
        Ok(result)
    }

    /// A server's raw config `timeout` (ms), when its config carried one.
    fn server_config_timeout(&self, name: &str) -> Option<f64> {
        self.server_timeouts.read().ok().and_then(|timeouts| timeouts.get(name).copied())
    }

    /// The registered name and transport a request name resolves to.
    fn server_facts(&self, server: &str) -> Option<(String, Transport)> {
        let servers = self.read_servers();
        servers
            .iter()
            .find(|entry| Self::server_answers_to(&entry.name, server))
            .map(|entry| (entry.name.clone(), entry.transport.clone()))
    }

    /// One connection lookup for a control call: a connected client, a
    /// configured row that is still connecting, or a name with no connection
    /// (unknown, or settled with no client).
    fn control_connect_lookup(&self, server: &str) -> ControlClientLookup {
        let servers = self.read_servers();
        let Some(entry) = servers.iter().find(|entry| Self::server_answers_to(&entry.name, server))
        else {
            return ControlClientLookup::NotConnected(format!(
                "MCP server not connected: {}",
                control_sanitize(server)
            ));
        };
        if let Some(client) = &entry.client {
            return ControlClientLookup::Connected(client.clone());
        }
        if entry.status == ConnectionStatus::Pending || self.is_connecting(&entry.name) {
            return ControlClientLookup::Connecting;
        }
        ControlClientLookup::NotConnected(format!(
            "MCP server not connected: {}",
            control_sanitize(server)
        ))
    }

    /// Resolves the client a control-channel call targets, waiting up to
    /// `deadline` for a configured server that is still connecting. The
    /// initial lookup resolves a connected client before the abort is
    /// consulted, as the reference does; a not-connected or unknown name is
    /// answered only after the abort check, so a pre-cancelled request takes
    /// the cancelled sentence.
    async fn control_connect_client(
        &self,
        server: &str,
        abort: &AbortHandle,
        deadline: tokio::time::Instant,
    ) -> Result<std::sync::Arc<tokio::sync::Mutex<Client>>, ControlCallError> {
        self.begin_connects();
        match self.control_connect_lookup(server) {
            ControlClientLookup::Connected(client) => return Ok(client),
            lookup => {
                if abort.is_aborted() {
                    return Err(ControlCallError::from_message(cancelled_message(server)));
                }
                if let ControlClientLookup::NotConnected(message) = lookup {
                    return Err(ControlCallError::from_message(message));
                }
            }
        }
        loop {
            let lookup = self.control_connect_lookup(server);
            let not_connected = match lookup {
                ControlClientLookup::Connected(client) => return Ok(client),
                ControlClientLookup::Connecting => None,
                ControlClientLookup::NotConnected(message) => Some(message),
            };
            if abort.is_aborted() {
                // A silenced abort (the host's control channel closed or a
                // replaced request id) still answers the cancelled sentence
                // here; the worker suppresses the frame itself.
                return Err(ControlCallError::from_message(cancelled_message(server)));
            }
            if let Some(message) = not_connected {
                return Err(ControlCallError::from_message(message));
            }
            if tokio::time::Instant::now() >= deadline {
                return Err(ControlCallError::from_message(format!(
                    "MCP server not connected: {}",
                    control_sanitize(server)
                )));
            }
            tokio::select! {
                biased;
                _ = abort.aborted() => {
                    return Err(ControlCallError::from_message(cancelled_message(server)));
                }
                () = tokio::time::sleep(Duration::from_millis(20)) => {}
            }
        }
    }

    /// The `mcp_call` control request's direct call: its `_meta` carries
    /// `progressToken` equal to the `tools/call` JSON-RPC id and no
    /// `claudecode/toolUseId`; the tool's own result, under the reference's
    /// URL-elicitation retry loop without a host dialog.
    pub async fn control_call(
        &self,
        server: &str,
        tool: &str,
        arguments: &Value,
        abort: AbortHandle,
        connect_deadline: tokio::time::Instant,
    ) -> Result<Value, ControlCallError> {
        let stop = StagedStopSignal::new(Some(abort.clone()), None);
        let _stop_monitor = stop.monitor();
        let client = self.control_connect_client(server, &abort, connect_deadline).await?;
        let Some((server_name, transport)) = self.server_facts(server) else {
            return Err(ControlCallError::from_message(format!(
                "MCP server not connected: {}",
                control_sanitize(server)
            )));
        };
        let server_timeout = self.server_config_timeout(&server_name);
        let arguments = DeepJson::new(clone_deep(arguments));
        let host = self.host.clone();
        let single_call = {
            let client = std::sync::Arc::clone(&client);
            let server_name = server_name.clone();
            let transport = transport.clone();
            let tool = tool.to_owned();
            let abort = abort.clone();
            move || {
                let host = host.clone();
                let client = std::sync::Arc::clone(&client);
                let server_name = server_name.clone();
                let transport = transport.clone();
                let tool = tool.clone();
                let arguments = arguments.clone();
                let abort = abort.clone();
                async move {
                    let activity = {
                        let timeout_ms = tool_call_timeout_ms(&host, server_timeout);
                        let deadline = tokio::time::Instant::now() + millis_duration(timeout_ms);
                        let guard = tokio::select! {
                            biased;
                            guard = tokio::time::timeout_at(deadline, client.lock()) => {
                                match guard {
                                    Ok(guard) => guard,
                                    Err(_) => {
                                        return Err(ToolCallError::message(tool_timeout_sentence(
                                            &server_name,
                                            &tool,
                                            timeout_ms,
                                        )));
                                    }
                                }
                            }
                            _ = abort.aborted() => {
                                return Err(ToolCallError::aborted(cancelled_message(&server_name)));
                            }
                        };
                        CallActivity::new(guard.connection_activity())
                    };
                    let call_host = host.clone();
                    let call_client = std::sync::Arc::clone(&client);
                    let call_server = server_name.clone();
                    let call_tool = tool.clone();
                    run_mcp_tool_call(
                        &host,
                        &server_name,
                        &tool,
                        &transport,
                        server_timeout,
                        std::sync::Arc::clone(&activity),
                        Some(abort),
                        async move {
                            Client::call_tool_control(
                                call_host,
                                &call_client,
                                &call_server,
                                &call_tool,
                                arguments.value(),
                                activity,
                            )
                            .await
                        },
                    )
                    .await
                }
            }
        };
        // Every phase observes the abort itself: the client-lock wait and the
        // in-flight call in `single_call`, and the hook/dialog awaits in the
        // URL-elicitation step through the request's shared stop signal, which
        // stays alive for the whole call. No outer select races the retry
        // future, so an abort cannot drop a pending cancellation notification.
        let wrapped = call_with_url_elicitation_retry(
            &self.host,
            &server_name,
            tool,
            UrlElicitationDialog::None,
            Some(&stop),
            single_call,
        )
        .await;
        match wrapped {
            Ok(result) => {
                if result.get("urlElicitationDeclined").is_some() {
                    return Err(ControlCallError::url_elicitation(control_declined_message(
                        &result,
                    )));
                }
                validate_tool_call_result(server, result).map_err(ControlCallError::from_message)
            }
            Err(error) if error.aborted => {
                stop.cancel().fire();
                Err(ControlCallError::from_message(cancelled_message(server)))
            }
            Err(error) if error.code == Some(URL_ELICITATION_REQUIRED) => {
                Err(ControlCallError::url_elicitation(control_required_message(&error)))
            }
            Err(error) => Err(ControlCallError::from_tool_call(error)),
        }
    }

    /// The staged `mcp_call` envelope: the managed-worker lane family's
    /// request validation, output collection and success content mapping.
    /// The host resolves the live session's handles at mapping time (the API
    /// client, the cwd and session cells the persisted result path resolves,
    /// and the model state the over-cap count request names). The lane
    /// fetch/write is a local filesystem read/write here; the paired
    /// deterministic surface is schema and token validation, lane-path and
    /// duplicate-output validation, the output collection checks, output
    /// production and the empty success.
    pub async fn control_call_staged(
        &self,
        request: &Value,
        server: &str,
        tool: &str,
        abort: AbortHandle,
        connect_deadline: tokio::time::Instant,
    ) -> Result<StagedOutcome, ControlCallError> {
        let client = self.control_connect_client(server, &abort, connect_deadline).await?;
        Ok(run_staged_call(request, server, tool, &client, &self.host, abort).await)
    }
}

/// The display metadata `tool_use_meta` reports for one registered MCP tool.
pub struct ToolDisplay {
    /// The tool's `annotations.title`, whitespace collapsed and trimmed.
    pub title: Option<String>,
    /// `displayName || serverInfoName || serverName`.
    pub server_display_name: Option<Value>,
    pub icon_url: Option<Value>,
}

/// Remove control characters, collapse whitespace runs to one space and trim.
pub(crate) fn collapse_spaces(text: &str) -> String {
    let kept: String = text
        .chars()
        .filter(|character| !matches!(character, '\u{0}'..='\u{8}' | '\u{e}'..='\u{1f}' | '\u{7f}'..='\u{9f}'))
        .collect();
    let mut out = String::with_capacity(kept.len());
    let mut space = false;
    for character in kept.chars() {
        if js_whitespace(character) {
            space = !out.is_empty();
            continue;
        }
        if space {
            out.push(' ');
            space = false;
        }
        out.push(character);
    }
    out
}

/// The reference's display-text sanitiser for a server's own name. The
/// reference iterates its strip of format (`Cf`), private-use (`Co`) and
/// unassigned (`Cn`) code points to a fixed point (ten rounds), then drops
/// default-ignorable code points and collapses spaces.
pub(crate) fn display_text(text: &str) -> String {
    let mut current = text.to_owned();
    for _ in 0..10 {
        let next = strip_format(&current);
        if next == current {
            break;
        }
        current = next;
    }
    let unnoted = DEFAULT_IGNORABLE
        .as_ref()
        .map_or_else(|| current.clone(), |regex| regex.replace_all(&current, "").into_owned());
    collapse_spaces(&unnoted)
}

pub(crate) fn strip_format(text: &str) -> String {
    let stripped = FORMAT_CATEGORIES
        .as_ref()
        .map_or_else(|| text.to_owned(), |regex| regex.replace_all(text, "").into_owned());
    DISPLAY_RANGES
        .as_ref()
        .map_or_else(|| stripped.clone(), |regex| regex.replace_all(&stripped, "").into_owned())
}

// The patterns are constants, so a compile failure is impossible; storing
// `Option` keeps the statics free of `expect`.
pub(crate) static FORMAT_CATEGORIES: std::sync::LazyLock<Option<regex::Regex>> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"[\p{Cf}\p{Co}\p{Cn}]").ok());

pub(crate) static DISPLAY_RANGES: std::sync::LazyLock<Option<regex::Regex>> =
    std::sync::LazyLock::new(|| {
        regex::Regex::new(
            r"[\u{200b}-\u{200f}\u{202a}-\u{202e}\u{2066}-\u{2069}\u{feff}\u{e000}-\u{f8ff}]",
        )
        .ok()
    });

pub(crate) static DEFAULT_IGNORABLE: std::sync::LazyLock<Option<regex::Regex>> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"\p{Default_Ignorable_Code_Point}").ok());

/// The helper on a transport, when it carries one.
pub(crate) fn helper_of_mut(transport: &mut Transport) -> Option<&mut HeadersHelper> {
    match transport {
        Transport::Sse { headers_helper, .. } | Transport::Http { headers_helper, .. } => {
            headers_helper.as_mut()
        }
        _ => None,
    }
}

/// A failed `headersHelper`: whether the guard abandoned it (a guard expiry
/// abandons the whole server connect, while a fast failure connects on the
/// static headers).
#[derive(Debug)]
pub(crate) struct HelperFailure {
    pub(crate) timed_out: bool,
}

/// The header map a remote server connects with: its static headers plus the
/// ones its `headersHelper` command returns, helper values winning. The
/// helper is skipped entirely when its source policy refuses it (an
/// untrusted repo) or when it references `${user_config.*}`; a fast failure
/// connects on its static headers alone, while a guard expiry abandons the
/// connect itself (measured 2026-11-20: the reference leaves the server
/// pending and connects nothing). Nothing else here reaches the host's
/// stderr sink: the reference stays silent on those paths.
pub(crate) async fn helper_headers(
    host: &Host,
    server: &str,
    url: &str,
    headers: &BTreeMap<String, String>,
    helper: Option<&HeadersHelper>,
) -> Result<BTreeMap<String, String>, ()> {
    let mut headers = headers.clone();
    let Some(helper) = helper else {
        return Ok(headers);
    };
    if let Some(reason) = &helper.refusal {
        // Measured 2026-11-20: a repo-scope refusal is the one helper path
        // that reaches stderr, in the reference's own sentence.
        host.stderr().write_stderr(reason);
        return Ok(headers);
    }
    if helper.command.contains("${user_config.") {
        // A user_config value substituted into a shell command would be
        // re-parsed by the shell; the reference refuses it.
        return Ok(headers);
    }
    match run_headers_helper(host, server, url, helper).await {
        Ok(helper_headers) => {
            headers.extend(helper_headers);
            Ok(headers)
        }
        Err(failure) => {
            if failure.timed_out {
                Err(())
            } else {
                Ok(headers)
            }
        }
    }
}

/// The helper's guard and output cap. The reference stops waiting on a slow
/// helper at about 2.2 s (measured: a 41.7 s helper is abandoned and reaped)
/// and caps its answer near a megabyte.
pub(crate) const HEADERS_HELPER_TIMEOUT: Duration = Duration::from_millis(2200);
pub(crate) const HEADERS_HELPER_MAX_OUTPUT: usize = 1_000_000;

/// The helper's answer parsed into its header map value: a JSON object whose
/// values are all strings. An answer nested deeper than
/// [`crate::support::JSON_MAX_DEPTH`] is reported once through the host's
/// stderr sink and refused like any malformed answer; a parse that needs the
/// unavailable shared worker is reported through the host's stderr sink and
/// is refused too.
/// Checked before the leader is reaped so an unusable answer can signal its
/// group while the pid is still allocated.
pub(crate) fn helper_answer(host: &Host, server: &str, answer: &[u8]) -> Option<Value> {
    if answer.is_empty() {
        return None;
    }
    let text = String::from_utf8_lossy(answer);
    match parse_json_checked(text.trim()) {
        Ok(value) => {
            value.as_object().is_some_and(|map| map.values().all(Value::is_string)).then_some(value)
        }
        Err(ParseFailure::TooDeep) => {
            report_json_too_deep(host, server);
            None
        }
        Err(ParseFailure::Unavailable) => {
            report_json_parser_unavailable(host, server);
            None
        }
        Err(ParseFailure::Invalid) => None,
    }
}

/// Gives the stderr drain a short grace to read what has already arrived,
/// then aborts it. The drain ends when the pipe does, but a helper that
/// backgrounds a stderr-inheriting child keeps it open; the grace bounds a
/// scheduler delay, not data volume (it only lets the drain observe the
/// pipe's EOF on a loaded machine), and without the join-then-abort the
/// success path parked a task.
async fn settle_drain(drain: &mut tokio::task::JoinHandle<()>) {
    let _ = tokio::time::timeout(Duration::from_millis(50), &mut *drain).await;
    drain.abort();
}

/// Runs a `headersHelper` command and parses its answer: a JSON object whose
/// values are all strings, the header map. The command runs through a shell
/// in the process's working directory with the environment the source policy
/// asks for; a timeout, a non-zero exit, an over-cap answer or any other
/// failure kills the group and refuses the answer.
pub(crate) async fn run_headers_helper(
    host: &Host,
    server: &str,
    url: &str,
    helper: &HeadersHelper,
) -> Result<BTreeMap<String, String>, HelperFailure> {
    let env = helper_env_from_os(host, server, url, helper.scrub);
    let mut process = tokio::process::Command::new("/bin/sh");
    process
        .arg("-c")
        .arg(&helper.command)
        .env_clear()
        .envs(env)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        // Its own process group, so the whole helper subtree is killable.
        .process_group(0);
    let fail = |timed_out: bool| HelperFailure { timed_out };
    let child = process.spawn().map_err(|_| fail(false))?;
    // Captured before any poll: `Child::id()` answers None afterwards.
    let pid = child.id().unwrap_or_default();
    // The guard owns the child, so a dropped future (the whole-connect
    // budget firing mid-helper) signals the group instead of leaking it.
    let mut group = GroupGuard::new(pid, child);
    let Some(mut stdout) = group.child.as_mut().and_then(|child| child.stdout.take()) else {
        return Err(fail(false));
    };
    let Some(stderr) = group.child.as_mut().and_then(|child| child.stderr.take()) else {
        return Err(fail(false));
    };
    // stderr has a task of its own that drains it to a sink: a verbose helper
    // (npm/npx wrappers) must not block on a full stderr pipe while the answer
    // streams.
    let mut drain = tokio::spawn(async move {
        let mut stderr = stderr;
        let mut buffer = [0u8; 4096];
        loop {
            match tokio::io::AsyncReadExt::read(&mut stderr, &mut buffer).await {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
        }
    });
    // Both pipes are read with a hard cap while the child runs: the answer
    // may not grow the client past the cap, and an over-cap answer blocks
    // the child until the guard kills the group rather than being buffered.
    let outcome = tokio::time::timeout(HEADERS_HELPER_TIMEOUT, async {
        let mut answer = Vec::new();
        let mut limited_out = (&mut stdout).take(HEADERS_HELPER_MAX_OUTPUT as u64 + 1);
        let answer_read = tokio::io::AsyncReadExt::read_to_end(&mut limited_out, &mut answer).await;
        // Over-cap is decided as soon as the cap-plus-one byte arrives: a
        // helper still writing, or idling with the pipe open, is killed now
        // rather than waited on until the guard.
        if answer.len() > HEADERS_HELPER_MAX_OUTPUT {
            return (answer_read, None, None);
        }
        // The answer's shape is known before the leader is reaped, so an
        // unusable answer signals its group now: after the reap the pid is
        // free for reuse and the group id could name a stranger. The parsed
        // map is kept so an accepted answer is never parsed a second time.
        let parsed = helper_answer(host, server, &answer);
        if parsed.is_none() {
            signal_group(pid);
        }
        let status = group.wait_child().await;
        group.mark_reaped();
        (answer_read, parsed, Some(status))
    })
    .await;
    let parsed = match outcome {
        Ok((Ok(_read), _, None)) => {
            kill_helper_group(&mut group).await;
            settle_drain(&mut drain).await;
            return Err(fail(false));
        }
        Ok((Ok(_read), parsed, Some(Ok(status)))) => {
            if !status.success() {
                // The wait above retired the guard's pid, so kill_helper_group
                // alone would leave the group unsignalled: an answer that was
                // usable skipped the pre-reap signal, and a failing helper's
                // backgrounded children must not outlive it. The spawn-captured
                // pid is signalled here, immediately after the reap, as the
                // reference does. The reaped leader's pid could in principle
                // have been reused, but backgrounded children keep the group id
                // allocated to this group, and a re-signal of a group the
                // pre-reap path already killed is an ESRCH no-op.
                signal_group(pid);
                kill_helper_group(&mut group).await;
                settle_drain(&mut drain).await;
                return Err(fail(false));
            }
            settle_drain(&mut drain).await;
            let Some(parsed) = parsed else {
                // The pre-reap check refused the answer and signalled the
                // group; a backgrounded child does not survive the exit.
                return Err(fail(false));
            };
            parsed
        }
        Ok((Err(_), _, _)) => {
            // As in the non-zero-exit arm: a usable answer skipped the
            // pre-reap signal, and `mark_reaped()` has already zeroed
            // `group.pid`, so signal the local spawn-captured pid before
            // calling `kill_helper_group` (an ESRCH no-op when the group is
            // already gone).
            signal_group(pid);
            kill_helper_group(&mut group).await;
            settle_drain(&mut drain).await;
            return Err(fail(false));
        }
        Ok((_, _, Some(Err(_)))) => {
            // As above: the wait failed after a usable answer, the pre-reap
            // signal did not run, and `mark_reaped()` has already zeroed
            // `group.pid`; signal the local spawn-captured pid from here.
            signal_group(pid);
            kill_helper_group(&mut group).await;
            settle_drain(&mut drain).await;
            return Err(fail(false));
        }
        Err(_) => {
            // A guard expiry abandons the server connect (measured
            // 2026-11-20: the reference leaves the server pending and sends
            // no MCP request at all).
            kill_helper_group(&mut group).await;
            settle_drain(&mut drain).await;
            return Err(fail(true));
        }
    };
    let Some(map) = parsed.as_object() else {
        return Err(fail(false));
    };
    let mut headers = BTreeMap::new();
    for (key, value) in map {
        let Some(value) = value.as_str() else {
            return Err(fail(false));
        };
        headers.insert(key.clone(), value.to_owned());
    }
    // A clean helper exit leaves its group alone, as the reference does: a
    // helper that backgrounds a child keeps it.
    group.disarm();
    Ok(headers)
}

/// The names the helper's environment never carries: the reference's
/// credential list plus a name whose `_`/`-` segment reads as a credential
/// word (measured 2026-11-20: `AWS_SECRET_ACCESS_KEY`, `MY_RANDOM_TOKEN`,
/// `DB_PASSWORD` and `SESSION_KEY` are removed while `NORMAL_VAR`,
/// `INPUT_SOMETHING`, `AUTH0_DOMAIN` and `HTTPS_PROXY` stay).
pub(crate) const SCRUBBED_ENV_NAMES: [&str; 15] = [
    "ANTHROPIC_API_KEY",
    "ANTHROPIC_AUTH_TOKEN",
    "ANTHROPIC_CUSTOM_HEADERS",
    "CLAUDE_CODE_OAUTH_TOKEN",
    "CLAUDE_CODE_OAUTH_REFRESH_TOKEN",
    "CLAUDE_CODE_ARTIFACTS_API_TOKEN",
    "CLAUDE_CODE_MEMORY_API_TOKEN",
    "CLAUDE_CODE_SLACK_TAG_TOKEN",
    "ANTHROPIC_FOUNDRY_API_KEY",
    "ANTHROPIC_FOUNDRY_AUTH_TOKEN",
    "ANTHROPIC_AWS_API_KEY",
    "ANTHROPIC_IDENTITY_TOKEN",
    "ANTHROPIC_IDENTITY_TOKEN_FILE",
    "ALL_INPUTS",
    "GITHUB_TOKEN",
];

pub(crate) fn helper_scrubbed(name: &str) -> bool {
    let upper = name.to_ascii_uppercase();
    let bare = upper.strip_prefix("INPUT_").unwrap_or(&upper);
    if SCRUBBED_ENV_NAMES.contains(&bare) || bare == "GH_TOKEN" {
        return true;
    }
    bare.split(['_', '-']).any(|segment| {
        matches!(
            segment,
            "TOKEN" | "SECRET" | "PASSWORD" | "PASSWD" | "CREDENTIAL" | "COOKIE" | "KEY"
        )
    })
}

/// The package-manager URL names the index sanitizer rewrites.
pub(crate) const INDEX_NAMES: [&str; 19] = [
    "PIP_INDEX_URL",
    "PIP_EXTRA_INDEX_URL",
    "PIP_FIND_LINKS",
    "UV_INDEX_URL",
    "UV_EXTRA_INDEX_URL",
    "UV_DEFAULT_INDEX",
    "UV_INDEX",
    "UV_FIND_LINKS",
    "UV_PUBLISH_URL",
    "TWINE_REPOSITORY_URL",
    "FLIT_INDEX_URL",
    "HATCH_INDEX_REPO",
    "NPM_CONFIG_REGISTRY",
    "YARN_REGISTRY",
    "YARN_NPM_REGISTRY_SERVER",
    "YARN_NPM_PUBLISH_REGISTRY",
    "COREPACK_NPM_REGISTRY",
    "BUN_CONFIG_REGISTRY",
    "GOPROXY",
];

/// The placeholder an index value falls back to when its credentials were
/// cut.
pub(crate) const INDEX_INVALID: &str = "http://index.invalid/";

/// The index-family detector. A name folds hyphens to underscores and loses a
/// leading `INPUT_` before the list and pattern checks.
pub(crate) fn index_family(name: &str) -> bool {
    static PATTERNED: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let normalized = name.to_ascii_uppercase().replace('-', "_");
    let bare = normalized.strip_prefix("INPUT_").unwrap_or(&normalized);
    if INDEX_NAMES.contains(&bare) {
        return true;
    }
    PATTERNED
        .get_or_init(|| {
            regex::Regex::new(
                r"(?i)^(?:CARGO_REGISTRIES_[A-Z0-9_]+_INDEX|POETRY_REPOSITORIES_[A-Z0-9_]+_URL|NPM_CONFIG_@[^:]+:REGISTRY)$",
            )
            .ok()
        })
        .as_ref()
        .is_some_and(|regex| regex.is_match(bare))
}

/// The family name each derivative value also feeds.
pub(crate) fn index_derivative(name: &str) -> Option<&'static str> {
    let normalized = name.to_ascii_uppercase().replace('-', "_");
    let bare = normalized.strip_prefix("INPUT_").unwrap_or(&normalized);
    match bare {
        "PIP_EXTRA_INDEX_URL" | "PIP_FIND_LINKS" => Some("PIP_INDEX_URL"),
        "UV_EXTRA_INDEX_URL" | "UV_INDEX" | "UV_FIND_LINKS" => Some("UV_DEFAULT_INDEX"),
        _ => None,
    }
}

/// A derived name stays out when it or its sibling is already set to a
/// non-empty value.
pub(crate) fn index_target_set(names: &[String], target: &str) -> bool {
    let mut wanted = vec![target];
    if target == "UV_DEFAULT_INDEX" {
        wanted.push("UV_INDEX_URL");
    }
    names.iter().any(|name| wanted.contains(&name.as_str()))
}

/// One index segment's rewrite.
pub(crate) struct IndexText {
    pub(crate) text: String,
    pub(crate) cut: bool,
    pub(crate) stripped: bool,
}

/// `decodeURIComponent`, with the raw text when the escapes are malformed.
pub(crate) fn decode_uri_component(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' {
            let Some(byte) =
                value.get(index + 1..index + 3).and_then(|hex| u8::from_str_radix(hex, 16).ok())
            else {
                return value.to_owned();
            };
            out.push(byte);
            index += 3;
        } else {
            out.push(bytes[index]);
            index += 1;
        }
    }
    String::from_utf8(out).unwrap_or_else(|_| value.to_owned())
}

/// Parse one URL segment, strip its userinfo, and cut a search or hash that
/// carries credentials.
pub(crate) fn index_url_text(segment: &str) -> IndexText {
    static USERINFO: OnceLock<Option<regex::Regex>> = OnceLock::new();
    let protocol_relative = segment.starts_with("//");
    let parseable = if protocol_relative { format!("https:{segment}") } else { segment.to_owned() };
    let parsed = reqwest::Url::parse(&parseable);
    let Ok(mut url) = parsed else {
        let regex =
            USERINFO.get_or_init(|| regex::Regex::new(r"^([a-z][a-z0-9+.-]*:)?//[^/?#]*@").ok());
        let text = regex.as_ref().map_or_else(
            || segment.to_owned(),
            |regex| regex.replace(segment, "$1//").into_owned(),
        );
        return if credential_url(&text) {
            IndexText { text: INDEX_INVALID.to_owned(), cut: true, stripped: false }
        } else {
            IndexText { cut: false, stripped: text != segment, text }
        };
    };
    let scheme = url.scheme();
    let credentials = url.password().is_some_and(|password| !password.is_empty())
        || (!url.username().is_empty()
            && (scheme == "http"
                || scheme == "https"
                || scheme.ends_with("+http")
                || scheme.ends_with("+https")));
    let stripped = credentials;
    if credentials {
        let _ = url.set_username("");
        let _ = url.set_password(None);
    }
    let mut cut = false;
    if url.query().is_some_and(|query| credential_url(&decode_uri_component(query))) {
        url.set_query(None);
        url.set_fragment(None);
        cut = true;
    }
    let text = if protocol_relative {
        url.as_str().strip_prefix("https:").unwrap_or(url.as_str()).to_owned()
    } else {
        url.as_str().to_owned()
    };
    IndexText { text, cut, stripped }
}

/// One index value's rewrite: which family it belongs to decides the
/// splitting, and any segment that carried credentials cuts the value.
pub(crate) struct IndexSanitized {
    pub(crate) value: String,
    pub(crate) cut: bool,
}

pub(crate) fn sanitize_index_value(name: &str, value: &str) -> IndexSanitized {
    if value.trim().is_empty() {
        return IndexSanitized { value: value.to_owned(), cut: false };
    }
    let normalized = name.to_ascii_uppercase().replace('-', "_");
    let bare = normalized.strip_prefix("INPUT_").unwrap_or(&normalized);
    let go_proxy = bare == "GOPROXY";
    let derivative = !normalized.starts_with("INPUT_") && index_derivative(&normalized).is_some();
    let separator = if go_proxy {
        Some(r"\s*[,|]\s*|\s+")
    } else if derivative {
        Some(r"\s+")
    } else {
        None
    };
    let pieces: Vec<String> = match separator {
        Some(pattern) => split_keeping_separators(value, pattern),
        None => vec![value.to_owned()],
    };
    let mut cut = false;
    let mut stopped = false;
    let mut rebuilt = String::new();
    for piece in pieces {
        if stopped {
            continue;
        }
        // A `NAME=` prefix on a URL is preserved around the rewritten URL.
        let prefix = equals_url_prefix(&piece);
        let rest = &piece[prefix.len()..];
        if !rest.starts_with("//") && !has_scheme(rest) {
            if !piece.trim().is_empty() && credential_url(&piece) {
                cut = true;
                rebuilt.push_str(if go_proxy { "off" } else { INDEX_INVALID });
                continue;
            }
            rebuilt.push_str(&piece);
            continue;
        }
        let text = index_url_text(rest);
        if text.cut || (text.stripped && (go_proxy || derivative)) {
            cut = true;
            if go_proxy {
                stopped = true;
                rebuilt.clear();
                rebuilt.push_str("off");
                continue;
            }
        }
        rebuilt.push_str(prefix);
        rebuilt.push_str(&text.text);
    }
    if go_proxy {
        let trimmed_length = rebuilt.trim_end_matches([',', '|']).trim_end().len();
        rebuilt.truncate(trimmed_length);
    }
    if !rebuilt.is_empty() && credential_url(&rebuilt) {
        return IndexSanitized {
            value: if go_proxy { "off" } else { INDEX_INVALID }.to_owned(),
            cut: true,
        };
    }
    IndexSanitized {
        value: if rebuilt.is_empty() { INDEX_INVALID.to_owned() } else { rebuilt },
        cut,
    }
}

/// JS `split` with a capturing separator keeps the separators in the list.
pub(crate) fn split_keeping_separators(value: &str, pattern: &str) -> Vec<String> {
    let Ok(regex) = regex::Regex::new(pattern) else {
        return vec![value.to_owned()];
    };
    let mut parts = Vec::new();
    let mut cursor = 0;
    for found in regex.find_iter(value) {
        parts.push(value[cursor..found.start()].to_owned());
        parts.push(found.as_str().to_owned());
        cursor = found.end();
    }
    parts.push(value[cursor..].to_owned());
    parts
}

/// The `NAME=` prefix a URL segment may carry: a dotted name and an equals
/// sign directly before a scheme-URL or a protocol-relative one.
pub(crate) fn equals_url_prefix(segment: &str) -> &str {
    let Some(equals) = segment.find('=') else {
        return "";
    };
    let (name, rest) = segment.split_at(equals + 1);
    let valid_name = !name.is_empty()
        && name[..equals]
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '.' | '-'));
    if valid_name && (rest.starts_with("//") || has_scheme(rest)) { name } else { "" }
}

/// A scheme with an authority.
pub(crate) fn has_scheme(value: &str) -> bool {
    static SCHEME: OnceLock<Option<regex::Regex>> = OnceLock::new();
    SCHEME
        .get_or_init(|| regex::Regex::new(r"(?i)^[a-z][a-z0-9+.-]*://").ok())
        .as_ref()
        .is_some_and(|regex| regex.is_match(value))
}

/// The derived name's origin, taken from the value's first URL-ish segment;
/// an unparseable or opaque origin falls back to the placeholder.
pub(crate) fn derived_index_origin(value: &str) -> String {
    let segment = value
        .split([' ', ',', '|', '\t', '\n'])
        .map(|part| {
            let prefix = equals_url_prefix(part);
            &part[prefix.len()..]
        })
        .find(|part| part.starts_with("//") || has_scheme(part));
    let Some(segment) = segment else {
        return INDEX_INVALID.to_owned();
    };
    let parseable =
        if segment.starts_with("//") { format!("https:{segment}") } else { segment.to_string() };
    match reqwest::Url::parse(&parseable) {
        Ok(url) if url.host().is_some() => {
            let mut origin = url.clone();
            origin.set_path("/");
            origin.set_query(None);
            origin.set_fragment(None);
            let _ = origin.set_username("");
            let _ = origin.set_password(None);
            origin.to_string()
        }
        _ => INDEX_INVALID.to_owned(),
    }
}

/// The helper's environment: the session's environment with the scrubbed
/// names removed, the reference's registry names respelled, and the
/// server extras added with any scrubbed value replaced by `REDACTED`.
/// The same derivation from an explicit base environment, so the scrub, the
/// respelling and the unscrubbed form are testable without touching the
/// process's own variables.
pub(crate) fn helper_env_from(
    base: Vec<(String, String)>,
    server: &str,
    url: &str,
    scrub: bool,
) -> Vec<(String, String)> {
    let mut env: Vec<(String, String)> = Vec::new();
    let mut secrets: Vec<String> = Vec::new();
    for (name, value) in base {
        if scrub && helper_scrubbed(&name) {
            if !value.is_empty() {
                secrets.push(value);
            }
            continue;
        }
        env.push((name, value));
    }
    if scrub {
        // Every index-family value is sanitized; a cut value (its credentials
        // were removed) also feeds its family's derived name unless that name
        // is already set. Measured 2026-11-25: userinfo is
        // stripped from every pip/uv/npm/yarn/cargo/poetry index URL, a
        // credentialed GOPROXY cuts to "off", and a clean GOPROXY keeps its
        // segments with the bare origin's trailing slash.
        let names: Vec<String> = env.iter().map(|(name, _)| name.clone()).collect();
        let mut respelled: Vec<(String, String)> = Vec::new();
        let mut updates: Vec<(usize, String)> = Vec::new();
        for (index, (name, value)) in env.iter().enumerate() {
            if !index_family(name) {
                continue;
            }
            let sanitized = sanitize_index_value(name, value);
            if sanitized.cut
                && let Some(target) = index_derivative(name)
            {
                let present = index_target_set(&names, target)
                    || respelled.iter().any(|(existing, _)| existing == target);
                if !present {
                    respelled.push((target.to_owned(), derived_index_origin(&sanitized.value)));
                }
            }
            if sanitized.value != *value {
                updates.push((index, sanitized.value));
            }
        }
        for (index, value) in updates {
            env[index].1 = value;
        }
        env.extend(respelled);
        secrets.sort_by_key(|secret| std::cmp::Reverse(secret.len()));
    }
    let mut extras: Vec<(String, String)> = vec![
        ("CLAUDE_CODE_MCP_SERVER_NAME".to_owned(), server.to_owned()),
        ("CLAUDE_CODE_MCP_SERVER_URL".to_owned(), url.to_owned()),
    ];
    for (_, value) in &mut extras {
        for secret in &secrets {
            *value = value.replace(secret.as_str(), "REDACTED");
        }
    }
    env.extend(extras);
    env
}

/// The helper's environment from the host's process snapshot plus the values
/// published after startup. The base is the host's startup snapshot
/// (`ChildEnvHost::process_env_pairs`), never a live `environ` walk; the
/// published entries join it before the scrub policy, so a project helper
/// gets what the reference's process-wide environment would give it and
/// nothing more. The per-child markers the reference adds only at spawn are
/// not in that environment, so the helper never sees a published one; an
/// inherited value stays as exported.
pub(crate) fn helper_env_from_os(
    host: &Host,
    server: &str,
    url: &str,
    scrub: bool,
) -> Vec<(String, String)> {
    let mut base: Vec<(String, String)> = host.child_env().process_env_pairs();
    base.extend(
        host.child_env()
            .child_env_entries()
            .into_iter()
            .filter(|(name, _)| !host.child_env().child_only_marker(name))
            .map(|(name, value)| (name, value.to_string_lossy().into_owned())),
    );
    helper_env_from(base, server, url, scrub)
}

impl McpHost {
    /// The `mcp_read_resource` control message (this method is
    /// `control_read_resource`): the reference's control-channel resource read.
    /// Resolves the live row by exact name, then runs its checks in order
    /// (managed policy, disabled, project approval, connected), reads
    /// `resources/read` under the connect budget per round, auto-fulfilling a
    /// modern-era `input_required` result round by round, validates the result
    /// against the resource schemas and projects each content to `[uri,
    /// mimeType?, text?, blob?, _meta?]`. Every error goes through the
    /// control sanitizer.
    #[allow(
        clippy::too_many_arguments,
        reason = "the control entry threads the cwd, project and config scopes beside the server, uri, filter and strict arguments"
    )]
    pub async fn control_read_resource(
        &self,
        server: &str,
        uri: &str,
        cwd: &Path,
        project_dir: &Path,
        config_dir: Option<&Path>,
        filters: &ProjectMcpFilters,
        strict: bool,
    ) -> Result<Value, String> {
        let result = self
            .control_read_resource_raw(server, uri, cwd, project_dir, config_dir, filters, strict)
            .await;
        result.map_err(|message| control_sanitize(&message))
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the control entry threads the cwd, project and config scopes beside the server, uri, filter and strict arguments"
    )]
    async fn control_read_resource_raw(
        &self,
        server: &str,
        uri: &str,
        cwd: &Path,
        project_dir: &Path,
        config_dir: Option<&Path>,
        filters: &ProjectMcpFilters,
        strict: bool,
    ) -> Result<Value, String> {
        // Resolve the live row by exact name and copy what the checks need
        // out of the lock before any await.
        let live = {
            let servers = self.read_servers();
            servers.iter().find(|entry| entry.name == server).map(|entry| {
                (
                    entry.status,
                    entry.source,
                    entry.client.clone(),
                    control_policy_config(entry).map(DeepJson::new),
                )
            })
        };
        let Some((status, source, client, policy_config)) = live else {
            // The reference's missing-connection arm answers the plain
            // not-connected sentence for a known configured server: the known
            // check is the host rows plus the reference's config lookup, which
            // skips an unapproved project entry and checks no policy or strict
            // gate, and a non-strict disabled entry reads the reference's
            // disabled sentence (the reference has a disabled client for it);
            // under `--strict-mcp-config` no configured row is listed, so only
            // the plain sentence applies.
            let known = self.has_server(server)
                || configured_known_entry(
                    &self.host,
                    cwd,
                    project_dir,
                    config_dir,
                    filters,
                    server,
                )
                .is_some();
            if !known {
                return Err(format!("Server not found: {}", control_sanitize(server)));
            }
            if !strict
                && self
                    .host
                    .settings()
                    .disabled_mcp_servers(cwd)
                    .iter()
                    .any(|disabled| disabled == server)
            {
                return Err(format!(
                    "MCP server {} is disabled \u{2014} enable it (mcp_toggle) before reading",
                    control_display_name(server)
                ));
            }
            return Err(format!("MCP server {} is not connected", control_sanitize(server)));
        };
        // A managed-policy block outranks the disabled and approval checks; the
        // row's config is rebuilt for a statically configured WebSocket row
        // whose status projection carries none.
        if policy_config
            .as_ref()
            .is_some_and(|config| McpPolicy::from_settings(&self.host, cwd).blocks(server, config))
        {
            return Err(format!(
                "MCP server {} is blocked by enterprise managed policy",
                control_sanitize(server)
            ));
        }
        if status == ConnectionStatus::Disabled
            || self
                .host
                .settings()
                .disabled_mcp_servers(cwd)
                .iter()
                .any(|disabled| disabled == server)
        {
            return Err(format!(
                "MCP server {} is disabled \u{2014} enable it (mcp_toggle) before reading",
                control_display_name(server)
            ));
        }
        if source == "project" && !self.host.settings().project_mcp_servers_approved(cwd) {
            return Err(format!(
                "MCP server {} is not approved for this project \u{2014} approve it in /mcp before reading",
                control_display_name(server)
            ));
        }
        // The live client is required for the request, and a detached row
        // (no client) reads pending.
        let client = match (status, client) {
            (ConnectionStatus::Connected | ConnectionStatus::Cached, Some(client)) => client,
            (ConnectionStatus::Connected | ConnectionStatus::Cached, None) => {
                return Err(format!(
                    "MCP server {} is not connected (status: pending)",
                    control_sanitize(server)
                ));
            }
            _ => {
                let shown =
                    if status == ConnectionStatus::Cached { "pending" } else { status.as_str() };
                return Err(format!(
                    "MCP server {} is not connected (status: {shown})",
                    control_sanitize(server)
                ));
            }
        };
        // The request loop over the live client runs under the connect budget:
        // each request round gets the budget, and handler waits stay outside
        // it.
        let budget = connect_budget(&self.host).duration;
        let response = match request_full_with_input_required(
            &self.host,
            &client,
            server,
            "resources/read",
            Some(json!({"uri": uri})),
            budget,
        )
        .await
        {
            Ok(response) => response,
            Err(InputRequiredError::Timeout) => {
                return Err("mcp_read_resource: Request timed out".to_owned());
            }
            Err(error) => {
                return Err(format!("mcp_read_resource: {}", error.into_message()));
            }
        };
        if let Some(error) = response.get("error") {
            let message = error.get("message").and_then(Value::as_str).unwrap_or_default();
            return Err(format!("mcp_read_resource: {message}"));
        }
        let result = response.get("result").cloned().unwrap_or(Value::Null);
        read_control_resource_result(&result)
    }
}

/// The config object the reference checks policy against for a live row: the
/// stored config, or the transport's config rebuilt for a statically
/// configured WebSocket row (whose status projection carries no config).
pub(crate) fn control_policy_config(entry: &McpServer) -> Option<Value> {
    if let Some(config) = &entry.dynamic_config {
        return Some(clone_deep(config));
    }
    match &entry.transport {
        Transport::Ws { url, .. } => Some(json!({"type": "ws", "url": url})),
        _ => None,
    }
}
