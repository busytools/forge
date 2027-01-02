//! Transport types, the connect orchestration that negotiates a server's
//! protocol era (the pre-2026-07-28 legacy wire or the 2026-07-28 modern
//! wire), and the WebSocket transport.

use std::collections::BTreeMap;
use std::net::{TcpStream, ToSocketAddrs};

use serde_json::{Value, json};
use tokio::sync::mpsc;

use crate::call::{CallActivity, ConnectionActivity, ServerRequestClaim};
use crate::client::{Client, InputRequiredReplay, call_params_with_replay, ws_cancel_handle};
use crate::config::{
    CLIENT_INFO, ConnectBudget, ConnectFailure, HeadersHelper, MCP_TIMEOUT_SENTENCE, McpHost,
    PROTOCOL_VERSION, REMOTE_CONNECT_RETRY_BACKOFFS_MS, RemoteAuth, connect_budget, connect_spec,
    connect_spec_with_hold, js_number_string, pool_each, prompt_commands,
    retryable_remote_connect_failure,
};
use crate::control::helper_headers;
use crate::elicitation::{
    ElicitationAbort, PendingRequestAbortGuard, answer_server_request,
    cancel_server_request_notification, claim_server_request, elicitation_complete,
};
use crate::host::{AllowRule, Host};
use crate::list::{fetch_resource_rows, list_all_walk};
use crate::skills::{
    SharedSkillClient, fetch_mcp_skills, mcp_skills_enabled, parse_skill_read_text,
};
use crate::support::{
    DeepJson, JSON_MAX_DEPTH, ParseFailure, drop_deep, js_trim, json_bytes,
    parse_json_bytes_checked, tool_name_matches,
};
use crate::tools::{ToolsChanged, capability_advertised, tools_capability_advertised};
use crate::transport::remote::{AbortOnDrop, RemoteClient, RemoteKind};
use crate::transport::schema::{apply_tool_schema_gates, initialize_result_failure};
use crate::transport::stdio::{
    Incoming, ResponseRouter, RouterCloseGuard, StdioClient, ToolCallError, called_result,
    called_tool_result, response_key,
};
use crate::transport::stream::message_union_dump;

pub mod remote;
pub mod schema;
pub mod stdio;
pub mod stream;

/// Reports one dropped JSON payload whose container nesting exceeded
/// [`crate::support::JSON_MAX_DEPTH`] through the host's stderr sink, naming
/// the server and the cap.
pub(crate) fn report_json_too_deep(host: &Host, server: &str) {
    host.stderr().write_stderr(&format!(
        "MCP server {server}: dropped a JSON payload nested deeper than {JSON_MAX_DEPTH} levels"
    ));
}

/// [`report_json_too_deep`] for a reader holding its connection's activity:
/// the first too-deep payload on one connection reports, and later ones stay
/// silent. A caller with no connection activity reports every time.
pub(crate) fn report_json_too_deep_for(
    host: &Host,
    server: &str,
    activity: Option<&ConnectionActivity>,
) {
    if activity.is_none_or(ConnectionActivity::claim_too_deep_report) {
        report_json_too_deep(host, server);
    }
}

/// Reports one dropped JSON payload in the 128..=512 depth range that the
/// shared deep-parse worker could not take, naming the server and the range,
/// through the host's stderr sink. The 128..=512 range is the depth where the
/// parse leaves the inline path for that worker; deeper payloads fail with
/// [`crate::support::ParseFailure::TooDeep`] before reaching it.
pub(crate) fn report_json_parser_unavailable(host: &Host, server: &str) {
    host.stderr().write_stderr(&format!(
        "MCP server {server}: JSON parser unavailable; dropped a JSON payload nested between {} and {JSON_MAX_DEPTH} levels",
        crate::support::INLINE_PARSE_MAX_DEPTH + 1
    ));
}

/// [`report_json_parser_unavailable`] for a reader holding its connection's
/// activity: the first unavailable parse on one connection reports, and later
/// ones stay silent. A caller with no connection activity reports every time.
pub(crate) fn report_json_parser_unavailable_for(
    host: &Host,
    server: &str,
    activity: Option<&ConnectionActivity>,
) {
    if activity.is_none_or(ConnectionActivity::claim_parser_unavailable_report) {
        report_json_parser_unavailable(host, server);
    }
}

pub(crate) fn timeout_sentence(name: &str, budget: ConnectBudget) -> String {
    format!(
        "MCP server \"{name}\" connection timed out after {}ms",
        js_number_string(budget.millis)
    )
}

/// The sentence a failed HTTP connect reports, or `None` when the server
/// answers (or is a stdio server with nothing to dial). Only a successful
/// connect counts as success: a host that does not resolve and a timeout each
/// report their own cause.
pub async fn connect_failure(host: &Host, name: &str, url: &str) -> Option<String> {
    connect_failure_within(name, url, connect_budget(host)).await
}

/// A test hook standing in for the blocking probe on the worker thread: it is
/// keyed by server name so a test's hook never steps on another server's probe.
#[cfg(test)]
pub(crate) type ProbeHook =
    std::sync::Arc<dyn Fn(&str, &str, ConnectBudget) -> Option<String> + Send + Sync>;

/// The probe replacement a test installed for one server name.
#[cfg(test)]
pub(crate) static PROBE_OVERRIDE: std::sync::Mutex<Option<(String, ProbeHook)>> =
    std::sync::Mutex::new(None);

/// One connect probe waiting on the shared worker.
pub(crate) struct ProbeJob {
    name: String,
    url: String,
    budget: ConnectBudget,
    reply: tokio::sync::oneshot::Sender<Option<String>>,
    /// The worker's queue slot, released when the worker dequeues the job so
    /// a held permit always guarantees a free channel slot while the
    /// outstanding work stays bounded to the queue plus the running probe.
    permit: tokio::sync::OwnedSemaphorePermit,
}

/// How many connect probes may wait behind the one probe thread, plus the one
/// the worker is running. A wedged resolver holds the worker; the bound stops
/// later failed connects and reconnects from piling jobs up for the host's
/// lifetime. A caller past the bound waits for a slot within its own budget
/// instead of failing immediately, so a configured remote connect batch
/// larger than the bound is not rejected outright.
pub(crate) const PROBE_QUEUE_CAPACITY: usize = 64;

/// The one thread every connect probe runs on and the bounded queued slots.
/// A resolver that never returns wedges the worker, not the process: each
/// caller still bounds itself with its own timeout, so probes cannot multiply
/// threads. There are [`PROBE_QUEUE_CAPACITY`] permits, one per channel slot;
/// the worker releases a job's permit when it dequeues it, so a caller holding
/// a permit always finds room to send and a full queue makes callers wait for
/// a slot within their own budget instead of growing without bound.
pub(crate) struct ProbeWorker {
    sender: std::sync::mpsc::SyncSender<ProbeJob>,
    permits: std::sync::Arc<tokio::sync::Semaphore>,
}

pub(crate) fn probe_worker() -> &'static ProbeWorker {
    static WORKER: std::sync::OnceLock<ProbeWorker> = std::sync::OnceLock::new();
    WORKER.get_or_init(|| {
        let (sender, receiver) = std::sync::mpsc::sync_channel::<ProbeJob>(PROBE_QUEUE_CAPACITY);
        let _ = std::thread::Builder::new().name("mcp-probe".to_owned()).spawn(move || {
            for job in receiver {
                // Release the queue slot as soon as the job is dequeued, so a
                // held permit always names a free channel slot during send
                // while the bound still covers the queued jobs plus the one
                // probe the worker is running.
                let ProbeJob { name, url, budget, reply, permit } = job;
                drop(permit);
                let _ = reply.send(run_probe(&name, &url, budget));
            }
        });
        ProbeWorker {
            sender,
            permits: std::sync::Arc::new(tokio::sync::Semaphore::new(PROBE_QUEUE_CAPACITY)),
        }
    })
}

#[cfg(test)]
impl ProbeWorker {
    /// The number of free queue slots, for tests proving a full queue waits
    /// for a slot instead of failing early.
    pub(crate) fn available_permits(&self) -> usize {
        self.permits.available_permits()
    }
}

fn run_probe(name: &str, url: &str, budget: ConnectBudget) -> Option<String> {
    #[cfg(test)]
    {
        let hook = PROBE_OVERRIDE
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .as_ref()
            .filter(|(server, _)| server == name)
            .map(|(_, hook)| std::sync::Arc::clone(hook));
        if let Some(hook) = hook {
            return hook(name, url, budget);
        }
    }
    probe(name, url, budget)
}

pub(crate) async fn connect_failure_within(
    name: &str,
    url: &str,
    budget: ConnectBudget,
) -> Option<String> {
    // The whole probe - name resolution and the wait for a queue slot
    // included - runs behind one deadline; a stalled resolver must not
    // outlive the reference's budget.
    let deadline = tokio::time::Instant::now() + budget.duration;
    if tokio::time::Instant::now() >= deadline {
        return Some(timeout_sentence(name, budget));
    }
    let worker = probe_worker();
    let Ok(permit) =
        tokio::time::timeout_at(deadline, std::sync::Arc::clone(&worker.permits).acquire_owned())
            .await
    else {
        return Some(timeout_sentence(name, budget));
    };
    let Ok(permit) = permit else {
        return Some(timeout_sentence(name, budget));
    };
    if tokio::time::Instant::now() >= deadline {
        return Some(timeout_sentence(name, budget));
    }
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let job =
        ProbeJob { name: name.to_owned(), url: url.to_owned(), budget, reply: sender, permit };
    // The held permit owns one queue slot (the worker releases it only as it
    // dequeues), so the channel cannot be full while this caller holds one; a
    // failed send means the worker thread is gone.
    if worker.sender.try_send(job).is_err() {
        return Some(timeout_sentence(name, budget));
    }
    match tokio::time::timeout_at(deadline, receiver).await {
        Ok(Ok(result)) => result,
        Ok(Err(_)) | Err(_) => Some(timeout_sentence(name, budget)),
    }
}

pub(crate) fn probe(name: &str, url: &str, budget: ConnectBudget) -> Option<String> {
    let (rest, default_port) = url
        .strip_prefix("https://")
        .map(|rest| (rest, 443u16))
        .or_else(|| url.strip_prefix("http://").map(|rest| (rest, 80u16)))?;
    let host_port = rest.split('/').next().unwrap_or(rest);
    let (host, port) = match host_port.split_once(':') {
        Some((host, port)) => (host, port.parse().ok()?),
        None => (host_port, default_port),
    };
    let Ok(mut addresses) = (host, port).to_socket_addrs() else {
        return Some(format!("getaddrinfo ENOTFOUND {host}"));
    };
    let Some(address) = addresses.next() else {
        return Some(format!("getaddrinfo ENOTFOUND {host}"));
    };
    match TcpStream::connect_timeout(&address, budget.duration) {
        Ok(_) => None,
        // Every failure is reported: a connect that did not succeed never
        // reads as "the server answers".
        Err(error) => Some(connect_error_sentence(name, &error, budget)),
    }
}

/// The reference's sentence for a failed connect.
pub(crate) fn connect_error_sentence(
    name: &str,
    error: &std::io::Error,
    budget: ConnectBudget,
) -> String {
    if error.kind() == std::io::ErrorKind::TimedOut || error.raw_os_error() == Some(libc::ETIMEDOUT)
    {
        return timeout_sentence(name, budget);
    }
    let code = match error.raw_os_error() {
        Some(code) if code == libc::ECONNREFUSED => "ECONNREFUSED",
        Some(code) if code == libc::ENETUNREACH => "ENETUNREACH",
        Some(code) if code == libc::EHOSTUNREACH => "EHOSTUNREACH",
        Some(code) if code == libc::ECONNRESET => "ECONNRESET",
        _ => "EIO",
    };
    format!("{code}: Unable to connect. Is the computer able to access the url?")
}

/// One server's transport configuration.
#[derive(Clone, Debug, PartialEq)]
pub enum Transport {
    Stdio {
        command: String,
        args: Vec<String>,
        env: BTreeMap<String, String>,
    },
    Sse {
        url: String,
        headers: BTreeMap<String, String>,
        /// The config's `headersHelper` command, run at connect time to add
        /// headers (measured 2026-11-20).
        headers_helper: Option<HeadersHelper>,
    },
    Http {
        url: String,
        headers: BTreeMap<String, String>,
        headers_helper: Option<HeadersHelper>,
    },
    /// A WebSocket server: one socket, JSON-RPC in text frames (measured
    /// 2026-11-27).
    Ws {
        url: String,
        headers: BTreeMap<String, String>,
    },
}

/// A configured server before connecting.
#[derive(Clone, Debug)]
pub struct ServerSpec {
    pub name: String,
    pub source: &'static str,
    pub transport: Transport,
    /// The normalized config `mcp_status` reports for the server, held in a
    /// [`DeepJson`] so a deep unknown key clones and drops iteratively.
    pub config: Option<DeepJson>,
    /// The schema-parsed config used for `mcp_set_servers` equality; `config`
    /// stays the `mcp_status` projection.
    pub raw_config: Option<DeepJson>,
    /// The config's `displayName` (`"displayName" in config`), carried to
    /// `tool_use_meta`.
    pub display_name: Option<DeepJson>,
    /// The config's `iconUrl`, carried to `tool_use_meta`.
    pub icon_url: Option<DeepJson>,
    /// The config's `type` as written; `None` when the entry carried none
    /// (`mcp_clear_auth` prints `"undefined"` for it).
    pub config_type: Option<String>,
    /// The config's raw `timeout` (ms), which bounds a tool call and caps the
    /// idle window when it is at least 1000.
    pub timeout: Option<f64>,
    /// The config's `alwaysLoad === true`: the server the startup awaits
    /// before the first turn even in the default nonblocking mode.
    pub always_load: bool,
}

/// What a handshake learned about a server.
pub struct Handshake {
    pub tools: Vec<Value>,
    /// The server's `prompts/list` rows, which `reload_skills` surfaces as
    /// `mcp__<server>__<prompt>` commands under the `tengu_mcp_skills` gate.
    pub prompts: Vec<Value>,
    /// The connect-time `resources/list` rows, memoised for
    /// `ListMcpResourcesTool` as the reference's `fetchResourcesForClient`
    /// does: the tool answers from this listing instead of asking again
    /// (measured 2026-11-30: the reference sends `resources/list` once per
    /// server). `None` when the server advertised no `resources` capability
    /// or the listing failed, so a tool call re-lists, as the reference's
    /// cache miss does.
    pub resource_rows: Option<Vec<Value>>,
    /// The `instructions` string the server's initialize result carried.
    pub instructions: Option<String>,
    /// The initialize result's `serverInfo`, which `mcp_status` reports.
    pub server_info: Option<Value>,
    /// The initialize result advertised the `resources` capability: the
    /// session advertises the three MCP resource tools (measured 2026-11-26:
    /// a tools-only server does not get them).
    pub resources: bool,
    /// The initialize result's `capabilities`.
    pub capabilities: Value,
    /// The protocol version the initialize result negotiated.
    pub protocol_version: Option<String>,
    /// The MCP-sourced skills loaded through the `skills/list` extension
    /// (`io.modelcontextprotocol/skills`), as command-like rows named
    /// `<server>:<skill>` with their frontmatter description.
    pub skills: Vec<Value>,
}

/// A user-typed MCP prompt command, resolved against its connected server.
pub struct McpPromptCommand {
    /// The server's configured name, as `prompts/get` addresses it.
    pub server: String,
    /// The prompt's own name, the `prompts/get` `name` parameter, or the
    /// full `<server>:<skill>` row name for an MCP-sourced skill.
    pub prompt: String,
    /// The command's full `mcp__<server>__<prompt>` name (or
    /// `<server>:<skill>` for an MCP-sourced skill).
    pub name: String,
    /// The prompt's declared arguments, in positional order.
    pub arguments: Vec<Value>,
    /// Whether this is an MCP-sourced skill row rendered locally from its
    /// stored SKILL.md (the reference's command) rather than a
    /// `prompts/get` prompt.
    pub is_skill: bool,
}

/// A server row's connection state. The wire spelling [`Self::as_str`] returns
/// is the kebab-case status every status surface reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ConnectionStatus {
    Pending,
    Connected,
    Failed,
    NeedsAuth,
    Disabled,
    /// The reference's cached group, which the wait surface reports beside
    /// connected; no connect lands a row in it.
    Cached,
}

impl ConnectionStatus {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Pending => "pending",
            Self::Connected => "connected",
            Self::Failed => "failed",
            Self::NeedsAuth => "needs-auth",
            Self::Disabled => "disabled",
            Self::Cached => "cached",
        }
    }
}

/// A connected server.
pub struct McpServer {
    pub name: String,
    pub source: &'static str,
    pub(crate) status: ConnectionStatus,
    /// The server's tools, as `tools/list` returned them.
    pub(crate) tools: Vec<Value>,
    /// The prompt commands its `prompts/list` rows became: named
    /// `mcp__<server>__<prompt>`, surfaced by `reload_skills` under the
    /// `tengu_mcp_skills` gate.
    pub(crate) commands: Vec<Value>,
    /// The connect-time `resources/list` memo `ListMcpResourcesTool` answers
    /// from; `None` when the capability was not advertised or the listing
    /// failed, so a tool call re-lists (the reference's cache-miss refetch).
    pub(crate) resource_rows: Option<Vec<Value>>,
    /// The initialize result's `instructions`, when it carried one.
    pub(crate) instructions: Option<String>,
    /// The initialize result advertised `resources`: the session advertises
    /// the three MCP resource tools (measured 2026-11-26).
    pub(crate) resources: bool,
    /// The transport a reconnect re-runs.
    pub(crate) transport: Transport,
    /// The live client; `None` while the server is disabled or failed.
    pub(crate) client: Option<std::sync::Arc<tokio::sync::Mutex<Client>>>,
    /// The connect failure's sentence, for a failed row.
    pub(crate) error: Option<String>,
    /// The reference's failed-state `errorCode` beside the sentence: the
    /// HTTP status, the transport errno/code, `CONNECTION_CLOSED`,
    /// `CONNECT_TIMEOUT` or `ENDPOINT_NOT_FOUND`.
    pub(crate) error_code: Option<String>,
    /// The initialize result's `serverInfo`, for a connected row.
    pub(crate) server_info: Option<Value>,
    /// The normalized config an `mcp_status` row reports, held in a
    /// [`DeepJson`] so a deep unknown key clones and drops iteratively.
    pub(crate) dynamic_config: Option<DeepJson>,
    /// The schema-parsed config `mcp_set_servers` equality compares against
    /// for a loaded server (`dynamic_config` carries the status projection
    /// there).
    pub(crate) equality_config: Option<DeepJson>,
    /// The config's `displayName`, when the key was present: the server's
    /// `mcpInfo.displayName`, reported in `tool_use_meta`.
    pub(crate) display_name: Option<Value>,
    /// The config's `iconUrl`, when the key was present.
    pub(crate) icon_url: Option<Value>,
    /// The config's `type` as written, for the clear-auth sentence.
    pub(crate) config_type: Option<String>,
    /// The initialize handshake's declared capabilities.
    pub(crate) capabilities: Value,
    /// The negotiated protocol version.
    pub(crate) protocol_version: Option<String>,
}

impl McpServer {
    /// The failed-state `errorCode` the reference's `ToolSearch` failed
    /// rows and control replies carry beside the sentence.
    pub(crate) fn error_code(&self) -> Option<&str> {
        self.error_code.as_deref()
    }

    /// Releases the row's tool list iteratively, so a deeply nested tool
    /// schema cannot recurse through serde's `Drop`.
    pub(crate) fn discard_tools(&mut self) {
        drop_deep(Value::Array(std::mem::take(&mut self.tools)));
    }

    /// Replaces the tool list, releasing the previous list iteratively.
    pub(crate) fn replace_tools(&mut self, tools: Vec<Value>) {
        drop_deep(Value::Array(std::mem::replace(&mut self.tools, tools)));
    }

    /// Releases the row's prompt command rows iteratively.
    pub(crate) fn discard_commands(&mut self) {
        drop_deep(Value::Array(std::mem::take(&mut self.commands)));
    }

    /// Releases the memoised resource rows iteratively.
    pub(crate) fn discard_resource_rows(&mut self) {
        if let Some(rows) = self.resource_rows.take() {
            drop_deep(Value::Array(rows));
        }
    }

    /// Releases `serverInfo` iteratively.
    pub(crate) fn discard_server_info(&mut self) {
        if let Some(info) = self.server_info.take() {
            drop_deep(info);
        }
    }

    /// Replaces `serverInfo`, releasing the previous value iteratively.
    pub(crate) fn replace_server_info(&mut self, info: Option<Value>) {
        if let Some(previous) = std::mem::replace(&mut self.server_info, info) {
            drop_deep(previous);
        }
    }

    /// Replaces the advertised capabilities, releasing the previous value
    /// iteratively.
    pub(crate) fn replace_capabilities(&mut self, capabilities: Value) {
        drop_deep(std::mem::replace(&mut self.capabilities, capabilities));
    }
}

impl Drop for McpServer {
    fn drop(&mut self) {
        // serde_json's derived Drop walks a Value's nesting recursively; a
        // row can hold parsed server frames (and a dynamic config's unknown
        // keys) tens of thousands of levels deep, so every value-carrying
        // field is released on an explicit stack. The `DeepJson` config
        // fields release their own values iteratively after this runs.
        self.discard_tools();
        self.discard_commands();
        self.discard_resource_rows();
        self.discard_server_info();
        if let Some(display_name) = self.display_name.take() {
            drop_deep(display_name);
        }
        if let Some(icon_url) = self.icon_url.take() {
            drop_deep(icon_url);
        }
        drop_deep(std::mem::replace(&mut self.capabilities, Value::Null));
    }
}

/// The launch-ready callback, shared by the immediate and the deferred
/// connect sets; whichever set settles last runs it.
pub(crate) type ReadyCallback =
    std::sync::Arc<std::sync::Mutex<Option<Box<dyn FnOnce() + Send + 'static>>>>;

/// One launch-time connect set, pooled by its transport kind's batch size.
pub(crate) struct LaunchConnector {
    pub(crate) host: std::sync::Arc<McpHost>,
    pub(crate) user_agent: String,
    pub(crate) deny: Vec<AllowRule>,
    pub(crate) reconnect: Option<mpsc::UnboundedSender<String>>,
    pub(crate) tools_changed: Option<ToolsChanged>,
    pub(crate) finish: std::sync::Arc<dyn Fn() + Send + Sync>,
    pub(crate) hold: bool,
}

impl LaunchConnector {
    /// Connects every spec in `specs` with at most `limit` in flight, then
    /// re-dials any remote server whose connect failed transiently.
    pub(crate) async fn connect_set(&self, specs: Vec<ServerSpec>, limit: usize) {
        let retry_specs = specs.clone();
        let connector = self.clone();
        pool_each(specs, limit, move |spec| {
            let connector = connector.clone();
            async move { connector.connect_one(spec).await }
        })
        .await;
        self.retry_transient_remote(&retry_specs, limit, &REMOTE_CONNECT_RETRY_BACKOFFS_MS).await;
    }

    pub(crate) async fn connect_one(self, spec: ServerSpec) {
        self.dial_one(spec).await;
        (self.finish)();
    }

    /// One connect attempt landing its row, without the ready callback the
    /// initial connect runs.
    pub(crate) async fn dial_one(&self, spec: ServerSpec) {
        // A transient retry dials while the row already reads failed, so the
        // mark keeps a tools-changed notice forwarded during this handshake
        // waiting for the row to land instead of dropping at the failed
        // status.
        let _connecting = self.host.mark_connecting(&spec.name);
        let tools_changed = self.tools_changed.as_ref().map(ToolsChanged::renew_gate);
        let (server, hold) = if self.hold {
            connect_spec_with_hold(
                self.host.host(),
                spec,
                &self.user_agent,
                self.reconnect.clone(),
                tools_changed,
            )
            .await
        } else {
            (
                connect_spec(
                    self.host.host(),
                    spec,
                    &self.user_agent,
                    self.reconnect.clone(),
                    tools_changed,
                )
                .await,
                None,
            )
        };
        // Register the hold before the row lands so no status read can catch
        // the outcome unheld.
        if let Some(window) = hold {
            self.host.hold_publish(&server.name, window);
        }
        self.host.set_server(server);
        // A deny rule on an MCP tool removes it from the advertised set as the
        // connect lands.
        self.host.retain_tools(|name| !tool_name_matches(&self.deny, name));
    }

    /// Re-dials remote servers still `failed` transiently after each backoff;
    /// the row stays `failed` with its connect sentence through the retries.
    pub(crate) async fn retry_transient_remote(
        &self,
        specs: &[ServerSpec],
        limit: usize,
        backoffs: &[u64],
    ) {
        let mut pending = self.failed_retryable_specs(specs);
        if pending.is_empty() {
            return;
        }
        for backoff in backoffs {
            tokio::time::sleep(std::time::Duration::from_millis(*backoff)).await;
            pending = self.failed_retryable_specs(&pending);
            if pending.is_empty() {
                return;
            }
            let connector = self.clone();
            let retrying = pending.clone();
            pool_each(retrying, limit, move |spec| {
                let connector = connector.clone();
                async move { connector.dial_one(spec).await }
            })
            .await;
        }
    }

    pub(crate) fn failed_retryable_specs(&self, specs: &[ServerSpec]) -> Vec<ServerSpec> {
        let servers = self.host.read_servers();
        specs
            .iter()
            .filter(|spec| {
                servers.iter().any(|server| {
                    server.name == spec.name
                        && server.transport == spec.transport
                        && retryable_remote_connect_failure(
                            &server.transport,
                            server.status,
                            server.error_code.as_deref(),
                        )
                })
            })
            .cloned()
            .collect()
    }
}

impl Clone for LaunchConnector {
    fn clone(&self) -> Self {
        Self {
            host: std::sync::Arc::clone(&self.host),
            user_agent: self.user_agent.clone(),
            deny: self.deny.clone(),
            reconnect: self.reconnect.clone(),
            tools_changed: self.tools_changed.clone(),
            finish: std::sync::Arc::clone(&self.finish),
            hold: self.hold,
        }
    }
}

pub(crate) async fn connect_transport(
    host: &Host,
    transport: &Transport,
    user_agent: &str,
    server: &str,
    auth: &RemoteAuth,
    reconnect: Option<mpsc::UnboundedSender<String>>,
    tools_changed: Option<ToolsChanged>,
) -> Result<(Client, Handshake), ConnectFailure> {
    connect_transport_within_queued(
        host,
        transport,
        user_agent,
        server,
        auth,
        connect_budget(host),
        reconnect,
        tools_changed,
    )
    .await
}

/// The connect with no reconnect queue, for the test probes that connect a
/// single transport and never re-dial it.
#[cfg(test)]
pub(crate) async fn connect_transport_within(
    host: &Host,
    transport: &Transport,
    user_agent: &str,
    server: &str,
    auth: &RemoteAuth,
    budget: ConnectBudget,
) -> Result<(Client, Handshake), ConnectFailure> {
    connect_transport_within_queued(host, transport, user_agent, server, auth, budget, None, None)
        .await
}

/// The connect budget: ONE deadline covers transport, discover and initialize.
/// The whole connect body is raced against one absolute instant, so a phase
/// cannot start a fresh budget.
#[cfg(test)]
pub(crate) async fn within_connect_budget<T, F>(
    budget: ConnectBudget,
    connect: F,
) -> Result<T, ConnectFailure>
where
    F: std::future::Future<Output = Result<T, ConnectFailure>>,
{
    within_connect_budget_deadline(budget, connect).await.map(|(value, _)| value)
}

/// `within_connect_budget` also answering the deadline the connect ran
/// under, so the skills extension can run inside the same budget without
/// letting a budget expiry fail a connected server.
pub(crate) async fn within_connect_budget_deadline<T, F>(
    budget: ConnectBudget,
    connect: F,
) -> Result<(T, tokio::time::Instant), ConnectFailure>
where
    F: std::future::Future<Output = Result<T, ConnectFailure>>,
{
    let deadline = tokio::time::Instant::now() + budget.duration;
    match tokio::time::timeout_at(deadline, connect).await {
        Ok(Ok(value)) => Ok((value, deadline)),
        Ok(Err(failure)) => Err(failure),
        Err(_) => Err(ConnectFailure::TimedOut(budget)),
    }
}

/// How a remote connect resolves its protocol era. A plain streamable-HTTP
/// server negotiates; every other remote transport keeps the legacy handshake.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Negotiation {
    Legacy,
    /// A plain streamable-HTTP dial. `probe` is the transport's env-or-gate
    /// decision resolved once per dial (`http_negotiates`), forced false by
    /// the era denylist; `false` skips the `server/discover` probe and runs
    /// the legacy handshake.
    Http {
        probe: bool,
    },
    /// A stdio dial. `probe` is the transport's env-or-gate decision resolved
    /// once per dial (`stdio_negotiates`), forced false by the era denylist;
    /// `false` runs the legacy handshake.
    Stdio {
        probe: bool,
    },
}

/// What a `server/discover` probe resolves to (measured 2026-12-08).
pub(crate) enum NegotiatedEra {
    /// The probe failed its modern checks; the legacy initialize handshake
    /// runs.
    Legacy,
    /// The DiscoverResult listed `2026-07-28`: no initialize, enveloped
    /// requests, and the discover result is the handshake.
    Modern { version: String, discover: Value },
}

/// The shared head of the reference's negotiation decision (measured
/// 2026-12-08): `MCP_PROTOCOL_NEGOTIATION` is JS-trimmed and matched exactly as `legacy`
/// or `auto`, an invalid value is ignored, and an unset value falls to the
/// transport's cached GrowthBook gate.
pub(crate) fn negotiation_env(host: &Host) -> Option<bool> {
    let value = host.settings().env_value("MCP_PROTOCOL_NEGOTIATION")?;
    match js_trim(&value) {
        "legacy" => Some(false),
        "auto" => Some(true),
        _ => None,
    }
}

/// The reference's negotiation decision for a plain streamable-HTTP server:
/// the env decision, else the cached gate `tengu_mcp_protocol_negotiation_http`,
/// whose default is TRUE (measured 2026-12-08).
pub(crate) fn http_negotiates(host: &Host) -> bool {
    negotiation_env(host).unwrap_or_else(|| {
        host.settings().feature_gate("tengu_mcp_protocol_negotiation_http", true)
    })
}

/// The reference's negotiation decision for a stdio server: the env decision
/// (the auto set includes stdio), else the cached gate
/// `tengu_mcp_protocol_negotiation_stdio`, whose default is FALSE (measured
/// 2026-12-08).
pub(crate) fn stdio_negotiates(host: &Host) -> bool {
    negotiation_env(host).unwrap_or_else(|| {
        host.settings().feature_gate("tengu_mcp_protocol_negotiation_stdio", false)
    })
}

/// The reference's era-negotiation denylist (measured 2026-12-08):
/// the cached `tengu_mcp_negotiation_server_denylist` gate is an array of
/// hostnames (or `*`) matched against the server config url's hostname,
/// lowercased, exactly or as a dot-suffix. `*` matches every server, a
/// url-less stdio entry included. A match forces the legacy era and the era
/// probe is skipped entirely (no `server/discover`).
pub(crate) fn negotiation_denylisted(host: &Host, url: Option<&str>) -> bool {
    let Some(entries) =
        host.settings().cached_feature_array("tengu_mcp_negotiation_server_denylist")
    else {
        return false;
    };
    denylist_matches(&entries, url)
}

/// The reference's listen denylist: the cached
/// `tengu_mcp_listen_server_denylist` gate names hostnames (or `*`) matched
/// against the server config url's hostname with the era denylist's matcher;
/// a match suppresses the connect-time `subscriptions/listen`.
pub(crate) fn listen_denylisted(host: &Host, url: Option<&str>) -> bool {
    let Some(entries) = host.settings().cached_feature_array("tengu_mcp_listen_server_denylist")
    else {
        return false;
    };
    denylist_matches(&entries, url)
}

/// The reference's matcher over the denylist entries.
pub(crate) fn denylist_matches(entries: &[String], url: Option<&str>) -> bool {
    if entries.is_empty() {
        return false;
    }
    if entries.iter().any(|entry| entry == "*") {
        return true;
    }
    let Some(url) = url else {
        return false;
    };
    let Ok(parsed) = reqwest::Url::parse(url) else {
        return false;
    };
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.to_lowercase();
    entries.iter().any(|entry| {
        if entry.is_empty() {
            return false;
        }
        let entry = entry.to_lowercase();
        host == entry || host.ends_with(&format!(".{entry}"))
    })
}

/// The SSE body stream is started inside this future but survives it - only
/// the handshake is raced.
pub(crate) async fn connect_transport_within_queued(
    host: &Host,
    transport: &Transport,
    user_agent: &str,
    server: &str,
    auth: &RemoteAuth,
    budget: ConnectBudget,
    reconnect: Option<mpsc::UnboundedSender<String>>,
    tools_changed: Option<ToolsChanged>,
) -> Result<(Client, Handshake), ConnectFailure> {
    let connect = async {
        match transport {
            Transport::Stdio { command, args, env } => {
                let mut client =
                    StdioClient::spawn(host, server, command, args, env, tools_changed.clone())
                        .await
                        .map_err(ConnectFailure::SpawnFailed)?;
                let handshake = client
                    .handshake(
                        None,
                        Negotiation::Stdio {
                            probe: stdio_negotiates(host) && !negotiation_denylisted(host, None),
                        },
                    )
                    .await?;
                Ok((Client::Stdio(client), handshake))
            }
            Transport::Sse { url, headers, headers_helper } => {
                let Ok(headers) =
                    helper_headers(host, server, url, headers, headers_helper.as_ref()).await
                else {
                    return Err(ConnectFailure::Abandoned);
                };
                if headers_helper.is_some() {
                    auth.record_resolved_headers(&headers);
                }
                let (client, handshake) = RemoteClient::connect(
                    host,
                    RemoteKind::Sse,
                    server,
                    url,
                    &headers,
                    user_agent,
                    auth,
                    None,
                    reconnect.clone(),
                    tools_changed.clone(),
                    true,
                    Negotiation::Legacy,
                )
                .await?;
                Ok((Client::Remote(client), handshake))
            }
            Transport::Ws { url, headers } => {
                // A close during the initial handshake rebuilds the connection,
                // as the reference's transport does. A successful retry hands
                // its client and listing to the row - a later turn lists the
                // rebuilt tools - and a retry that closes too settles pending
                // (measured 2026-12-13: refresh adopts the rebuilt echo2 list,
                // close-handshake ends pending).
                let mut retried = false;
                loop {
                    let mut client = WsClient::connect(
                        host.clone(),
                        url,
                        headers,
                        user_agent,
                        server,
                        tools_changed.clone(),
                    )
                    .await?;
                    match client.handshake().await {
                        Ok(handshake) => break Ok((Client::Ws(client), handshake)),
                        Err(error) if error == WS_CONNECTION_CLOSED && !retried => {
                            retried = true;
                        }
                        Err(error) if error == WS_CONNECTION_CLOSED => {
                            break Err(ConnectFailure::Abandoned);
                        }
                        Err(error) => break Err(ConnectFailure::Message(error)),
                    }
                }
            }
            Transport::Http { url, headers, headers_helper } => {
                let Ok(headers) =
                    helper_headers(host, server, url, headers, headers_helper.as_ref()).await
                else {
                    return Err(ConnectFailure::Abandoned);
                };
                if headers_helper.is_some() {
                    auth.record_resolved_headers(&headers);
                }
                let probe = http_negotiates(host) && !negotiation_denylisted(host, Some(url));
                let attempt = RemoteClient::connect(
                    host,
                    RemoteKind::Http,
                    server,
                    url,
                    &headers,
                    user_agent,
                    auth,
                    None,
                    reconnect.clone(),
                    tools_changed.clone(),
                    true,
                    Negotiation::Http { probe },
                )
                .await;
                let (client, handshake) = match attempt {
                    Ok(pair) => pair,
                    Err(failure) => {
                        // The reference's rescue (measured
                        // 2026-12-09): a `server/discover`
                        // probe that exhausts its budget or fails before
                        // answering closes the probe transport and reconnects
                        // pinned legacy within the remaining budget; the
                        // original sentence stands only when that dial fails
                        // without an auth refusal (401 or 403), which the
                        // connect's own classification takes. The retry is an
                        // explicit legacy decision, so it sends no second
                        // `server/discover` (measured: one probe per connect;
                        // the 401 retry's `Negotiation::Legacy` warm-up is a
                        // different path).
                        if probe && (auth.probe_timed_out() || auth.probe_failed()) {
                            auth.reset_response();
                            return match RemoteClient::connect(
                                host,
                                RemoteKind::Http,
                                server,
                                url,
                                &headers,
                                user_agent,
                                auth,
                                None,
                                reconnect.clone(),
                                tools_changed.clone(),
                                true,
                                Negotiation::Http { probe: false },
                            )
                            .await
                            {
                                Ok((client, handshake)) => Ok((Client::Remote(client), handshake)),
                                // A 401 or 403 on the pinned-legacy retry
                                // surfaces that attempt's own sentence.
                                Err(retry) if matches!(auth.last_status(), Some(401 | 403)) => {
                                    Err(ConnectFailure::Message(retry))
                                }
                                Err(_) => Err(ConnectFailure::Message(failure)),
                            };
                        }
                        return Err(ConnectFailure::Message(failure));
                    }
                };
                Ok((Client::Remote(client), handshake))
            }
        }
    };
    match within_connect_budget_deadline(budget, connect).await {
        Ok(((mut client, mut handshake), deadline)) => {
            // The asynchronous capability lists and the MCP skills extension
            // share the one connect budget; a skills fetch that reaches it
            // returns the skills loaded so far without failing the connect.
            finish_handshake(host, &mut client, &mut handshake, transport, server, Some(deadline))
                .await;
            Ok((client, handshake))
        }
        Err(failure) => {
            // A remote 401 or 403 the refresh could not answer is the
            // reference's auth-required path (measured 2026-11-26; 403
            // measured 2026-12-27). The request's own error is the POST
            // sentence over the response body, so the status cell is what
            // classifies it.
            let auth_required = matches!(transport, Transport::Http { .. } | Transport::Sse { .. })
                && matches!(auth.last_status(), Some(401 | 403));
            if auth_required && let ConnectFailure::Message(sentence) = &failure {
                return Err(ConnectFailure::AuthRequired { sentence: sentence.clone() });
            }
            Err(failure)
        }
    }
}

/// Finishes a handshake: the MCP skills extension runs under its gate, then
/// the tool schema gates apply. The whole skills fetch is bounded by
/// `deadline` (the connect budget when one is in force); a fetch that
/// reaches it answers the skills it loaded so far and never fails the
/// connect, as the reference's `fetchMcpSkillsForClient` never rejects.
pub(crate) async fn finish_handshake(
    host: &Host,
    client: &mut Client,
    handshake: &mut Handshake,
    transport: &Transport,
    server: &str,
    deadline: Option<tokio::time::Instant>,
) {
    if mcp_skills_enabled(host, &handshake.capabilities) {
        let capabilities = handshake.capabilities.clone();
        let skills = {
            let shared = SharedSkillClient(tokio::sync::Mutex::new(&mut *client));
            fetch_mcp_skills(host, &shared, server, &capabilities, deadline).await
        };
        handshake.skills = skills;
    }
    let tools = std::mem::take(&mut handshake.tools);
    handshake.tools = apply_tool_schema_gates(host, transport, tools);
}

/// A connected server's commands: its prompt commands, then the MCP-sourced
/// skill rows the skills extension loaded.
pub(crate) fn server_commands(
    server: &str,
    config: Option<&Value>,
    prompts: &[Value],
    skills: &[Value],
) -> Vec<Value> {
    let mut commands = prompt_commands(server, config, prompts);
    commands.extend(skills.iter().cloned());
    commands
}

/// A `type: "ws"` MCP server: one WebSocket, JSON-RPC carried in text frames.
/// The handshake is the other remote transports' (initialize, initialized,
/// then the capability lists); `server/discover` is not sent over ws
/// (measured 2026-11-27). A reader task owns the socket's read
/// side for the whole connection, so server-initiated requests and
/// notifications are handled as they arrive rather than only while one of
/// the client's own requests is in flight.
pub(crate) struct WsClient {
    /// The host seam, for the reader's server-request handlers.
    host: Host,
    /// Shared with the reader (pongs) and the server-request handlers
    /// (replies), so frames never interleave. Cleared when a stalled write
    /// abandons the generation, so later requests rebuild.
    writer: Option<std::sync::Arc<tokio::sync::Mutex<crate::websocket::Writer>>>,
    /// Abort handles for the whole-frame write tasks spawned on the current
    /// socket generation (request frames and cancellation frames), so a
    /// rebuild or abandonment aborts a stalled write and drops the old write
    /// half instead of leaking the task and socket.
    write_tasks: std::sync::Arc<std::sync::Mutex<Vec<tokio::task::AbortHandle>>>,
    /// Whether the current socket generation is still live: cleared when the
    /// generation is abandoned and swapped out on a rebuild, so a cancellation
    /// handle captured for an old generation writes nothing.
    generation_live: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The current socket generation's id-keyed pending responses, replaced
    /// on a rebuild.
    router: std::sync::Arc<ResponseRouter>,
    /// Aborts the current socket generation's reader when dropped.
    _reader: AbortOnDrop<()>,
    next_id: u64,
    url: String,
    headers: BTreeMap<String, String>,
    user_agent: String,
    /// The config key, which the reader's server-request handlers and
    /// tools-changed notice name.
    server: String,
    /// This connection's tools-changed forwarding state, advertised from the
    /// handshake capability and shared with its reader.
    pub(crate) tools_changed: Option<ToolsChanged>,
    /// The connection's shared call state, updated by progress
    /// notifications and elicitation handlers.
    pub(crate) activity: std::sync::Arc<ConnectionActivity>,
    /// The handshake has completed: a close now rebuilds the connection
    /// instead of failing the connect.
    rebuild_ready: bool,
    /// Set when one of this connection's own requests observed a close, which
    /// the handshake end check reads; a close the idle reader sees alone must
    /// not fail a completed connect.
    closed: bool,
}

/// The reference's ws transport close sentence, which an in-flight
/// request answers while the transport rebuilds behind it (measured
/// 2026-12-13).
pub(crate) const WS_CONNECTION_CLOSED: &str = "Connection closed";

impl Drop for WsClient {
    /// A dropped client marks its connection closed so no task spawned during
    /// teardown can outlive it; the reader field aborts the socket reader and
    /// any write task still pending on the generation is aborted with it. The
    /// client owns its connection activity (a rebuild candidate carries its
    /// own), so dropping it closes that activity.
    fn drop(&mut self) {
        self.generation_live.store(false, std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut tasks) = self.write_tasks.lock() {
            for task in tasks.drain(..) {
                task.abort();
            }
        }
        self.activity.close();
    }
}

#[cfg(test)]
impl WsClient {
    /// A cancellation handle for the current live socket generation.
    pub(crate) fn test_cancel_handle(&self) -> Option<crate::client::CancelHandle> {
        self.writer.as_ref().map(|writer| {
            ws_cancel_handle(
                std::sync::Arc::clone(writer),
                std::sync::Arc::clone(&self.activity),
                std::sync::Arc::clone(&self.write_tasks),
                std::sync::Arc::clone(&self.generation_live),
            )
        })
    }
}

/// The dial sentence for a WebSocket url that could not be opened: the origin
/// drops the path, as the measured sentence does.
pub(crate) fn ws_dial_failure(url: &str) -> String {
    let origin = url.split_once("://").map_or_else(
        || url.to_owned(),
        |(scheme, rest)| {
            let host = rest.split('/').next().unwrap_or(rest);
            format!("{scheme}://{host}")
        },
    );
    format!("WebSocket connection to '{origin}' failed: Failed to connect")
}

/// The upgrade headers a ws dial carries: the `mcp` subprotocol the reference
/// requests, the user agent, and the server's own headers.
pub(crate) fn ws_request_headers(
    headers: &BTreeMap<String, String>,
    user_agent: &str,
) -> Vec<(String, String)> {
    let mut extra = vec![
        ("Sec-WebSocket-Protocol".to_owned(), "mcp".to_owned()),
        ("User-Agent".to_owned(), user_agent.to_owned()),
    ];
    extra.extend(headers.iter().map(|(name, value)| (name.clone(), value.clone())));
    extra
}

/// One dialed socket generation: the split writer, the router its reader
/// routes responses into, and the reader task.
pub(crate) struct WsGeneration {
    writer: std::sync::Arc<tokio::sync::Mutex<crate::websocket::Writer>>,
    router: std::sync::Arc<ResponseRouter>,
    reader: AbortOnDrop<()>,
}

/// Dials one fresh ws socket generation and starts its reader task.
pub(crate) async fn dial_ws(
    host: &Host,
    url: &str,
    headers: &BTreeMap<String, String>,
    user_agent: &str,
    server: &str,
    activity: std::sync::Arc<ConnectionActivity>,
    tools_changed: Option<ToolsChanged>,
) -> Result<WsGeneration, String> {
    let extra = ws_request_headers(headers, user_agent);
    let extra_ca_certs =
        if url.starts_with("wss://") { host.http().extra_ca_certs(url) } else { Vec::new() };
    let conn = crate::websocket::Connection::dial_with_extra_ca_certs(url, &extra, &extra_ca_certs)
        .await
        .map_err(|_| ws_dial_failure(url))?;
    let (reader, writer) = conn.split(crate::websocket::MAX_MESSAGE_BYTES);
    let writer = std::sync::Arc::new(tokio::sync::Mutex::new(writer));
    let router = std::sync::Arc::new(ResponseRouter::new());
    let handle = tokio::spawn(ws_reader(
        host.clone(),
        server.to_owned(),
        reader,
        std::sync::Arc::clone(&writer),
        std::sync::Arc::clone(&router),
        activity,
        tools_changed,
    ));
    Ok(WsGeneration { writer, router, reader: AbortOnDrop::new(handle) })
}

/// Claims one ws server-request handler latch after the reader's generation
/// check: a closed activity answers `None` so the caller returns an empty
/// future without claiming a latch; an open activity claims the latch and,
/// for `elicitation/create`, its abort latches synchronously before the
/// handler future is returned.
pub(crate) fn claim_ws_server_request(
    activity: &std::sync::Arc<ConnectionActivity>,
    method: &str,
    id: &Value,
) -> Option<(ServerRequestClaim, Option<ElicitationAbort>)> {
    if activity.is_closed() {
        return None;
    }
    Some(claim_server_request(activity, method, &response_key(id)))
}

/// The future answering one server-initiated request over a ws connection:
/// the reader spawns it on its generation's handler set, and the reply writes
/// through the shared writer mutex so it never interleaves with a request
/// frame. A closed activity returns an empty future without claiming a latch;
/// otherwise the latch is claimed synchronously before the future is returned
/// so a reader-side cancel reaches it. The reply write is skipped when the
/// handler latch fired. Returning the boxed future from a synchronous helper
/// keeps its `Send` check off the reader's async state machine.
pub(crate) fn answer_server_request_ws(
    host: Host,
    server: String,
    writer: std::sync::Arc<tokio::sync::Mutex<crate::websocket::Writer>>,
    activity: std::sync::Arc<ConnectionActivity>,
    method: String,
    params: Value,
    id: Value,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'static>> {
    let Some((claim, abort)) = claim_ws_server_request(&activity, &method, &id) else {
        return Box::pin(async {});
    };
    Box::pin(async move {
        let reply =
            answer_server_request(&host, &server, &method, &params, &id, &activity, abort).await;
        if claim.is_aborted() {
            return;
        }
        let payload = json_bytes(&reply);
        let mut writer = writer.lock().await;
        if claim.is_aborted() {
            return;
        }
        let _ = writer.send(0x1, &payload).await;
    })
}

/// Reads the socket for the life of a ws connection generation:
/// notifications reach their handlers, server-initiated requests are
/// answered as they arrive, and responses are routed by JSON-RPC id. The
/// reference's transport runs one reader for the whole connection, so an idle
/// server's request is answered even while the client has none of its own in
/// flight.
pub(crate) async fn ws_reader(
    host: Host,
    server: String,
    mut reader: crate::websocket::Reader,
    writer: std::sync::Arc<tokio::sync::Mutex<crate::websocket::Writer>>,
    router: std::sync::Arc<ResponseRouter>,
    activity: std::sync::Arc<ConnectionActivity>,
    tools_changed: Option<ToolsChanged>,
) {
    let _close = RouterCloseGuard(std::sync::Arc::clone(&router));
    // The reader owns its server-request handlers: a rebuild or a client drop
    // aborts the reader, and dropping the set cancels the pending handlers so
    // their elicitation guard and writer handle go with the old socket.
    let mut handlers: tokio::task::JoinSet<()> = tokio::task::JoinSet::new();
    // Explicit aborts on each close branch withdraw the pending server-request
    // handlers before the router reports the close; the guard covers a reader
    // task aborted from outside, whose drop withdraws the handlers instead.
    let _pending = PendingRequestAbortGuard(std::sync::Arc::clone(&activity));
    let mut fragments: Option<Vec<u8>> = None;
    loop {
        let (opcode, fin, payload) = match reader.read().await {
            Ok(Some(frame)) => frame,
            Ok(None) => {
                activity.abort_server_requests();
                router.route(Incoming::Closed(WS_CONNECTION_CLOSED.to_owned()));
                return;
            }
            Err(_error) => {
                // The reference's ws transport rejects pending requests with
                // its close sentence when the socket ends, whatever the read
                // failure; the in-flight request takes that sentence and the
                // transport rebuilds.
                activity.abort_server_requests();
                router.route(Incoming::Closed(WS_CONNECTION_CLOSED.to_owned()));
                return;
            }
        };
        let complete = match opcode {
            0x1 => {
                // A text message that does not end here is the first fragment
                // of an RFC 6455 fragmented message.
                if fin {
                    Some(payload)
                } else {
                    fragments = Some(payload);
                    None
                }
            }
            0x0 => {
                // A continuation frame appends to the open message; a
                // reassembled message over the cap closes the connection
                // rather than growing without bound, through the same close
                // path as a protocol close so the in-flight request takes the
                // close sentence and the transport rebuilds.
                if let Some(buffer) = fragments.as_mut() {
                    if buffer.len().saturating_add(payload.len())
                        > crate::websocket::MAX_MESSAGE_BYTES
                    {
                        activity.abort_server_requests();
                        router.route(Incoming::Closed(WS_CONNECTION_CLOSED.to_owned()));
                        return;
                    }
                    buffer.extend_from_slice(&payload);
                    if fin { fragments.take() } else { None }
                } else {
                    None
                }
            }
            0x8 => {
                activity.abort_server_requests();
                router.route(Incoming::Closed(WS_CONNECTION_CLOSED.to_owned()));
                return;
            }
            0x9 => {
                // A client masks every frame it sends, pongs included.
                let _ = writer.lock().await.send(0xA, &payload).await;
                None
            }
            _ => None,
        };
        let Some(complete) = complete else {
            continue;
        };
        // The reference skips a frame it cannot parse, as the stdio and remote
        // readers skip unparseable lines. A frame past the depth cap is
        // reported once per connection instead of vanishing silently, and a
        // worker that cannot take the parse reports once per connection too.
        let message = match parse_json_bytes_checked(&complete) {
            Ok(message) => message,
            Err(ParseFailure::TooDeep) => {
                report_json_too_deep_for(&host, &server, Some(&activity));
                continue;
            }
            Err(ParseFailure::Unavailable) => {
                report_json_parser_unavailable_for(&host, &server, Some(&activity));
                continue;
            }
            Err(ParseFailure::Invalid) => continue,
        };
        // The reference's reader skips a message that fails the JSON-RPC
        // union and keeps reading; a response carrying the pending numeric id
        // never settles the request.
        if message_union_dump(&message).is_some() {
            if let Some(id) = message.get("id").and_then(Value::as_u64) {
                router.route(Incoming::Poison(id));
            }
            continue;
        }
        if let Some(method) = message.get("method").and_then(Value::as_str).map(str::to_owned) {
            let params = message.get("params").cloned().unwrap_or(Value::Null);
            if let Some(request_id) = message.get("id").cloned() {
                handlers.spawn(answer_server_request_ws(
                    host.clone(),
                    server.clone(),
                    std::sync::Arc::clone(&writer),
                    std::sync::Arc::clone(&activity),
                    method,
                    params,
                    request_id,
                ));
                while handlers.try_join_next().is_some() {}
            } else if method == "notifications/progress" {
                activity.progress(&params);
            } else if method == "notifications/cancelled" {
                cancel_server_request_notification(&activity, &params);
            } else if method == "notifications/elicitation/complete" {
                elicitation_complete(&host, &server, &params);
            } else if method == "notifications/tools/list_changed"
                && let Some(tools_changed) = &tools_changed
            {
                tools_changed.notify(&server);
            }
            continue;
        }
        if message.get("method").is_none() && message.get("id").is_some() {
            router.route(Incoming::Message(message));
        }
    }
}

impl WsClient {
    /// Dials the WebSocket, completes the upgrade with the `mcp` subprotocol
    /// the reference requests, and verifies the accept token.
    pub(crate) async fn connect(
        host: Host,
        url: &str,
        headers: &BTreeMap<String, String>,
        user_agent: &str,
        server: &str,
        tools_changed: Option<ToolsChanged>,
    ) -> Result<WsClient, String> {
        let activity = std::sync::Arc::new(ConnectionActivity::default());
        let generation = dial_ws(
            &host,
            url,
            headers,
            user_agent,
            server,
            std::sync::Arc::clone(&activity),
            tools_changed.clone(),
        )
        .await?;
        Ok(WsClient {
            host,
            writer: Some(generation.writer),
            write_tasks: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            generation_live: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            router: generation.router,
            _reader: generation.reader,
            next_id: 0,
            url: url.to_owned(),
            headers: headers.clone(),
            user_agent: user_agent.to_owned(),
            server: server.to_owned(),
            tools_changed,
            activity,
            rebuild_ready: false,
            closed: false,
        })
    }

    /// The reference's ws transport rebuild: a fresh dial and handshake
    /// (initialize, notifications/initialized, the capability lists),
    /// restoring the connection behind an in-flight request that already
    /// answered the close sentence (measured 2026-12-13, close-call). The
    /// whole dial and handshake are bounded by `deadline` - the caller's
    /// request deadline or the connection budget (`MCP_TIMEOUT`) - so a
    /// server that accepts a new socket and never answers the rebuild
    /// handshake cannot wedge the websocket client.
    async fn rebuild_by(&mut self, deadline: tokio::time::Instant) -> Result<(), String> {
        match tokio::time::timeout_at(deadline, self.rebuild_within(deadline)).await {
            Ok(result) => result,
            Err(_) => Err(MCP_TIMEOUT_SENTENCE.to_owned()),
        }
    }

    #[allow(
        clippy::used_underscore_binding,
        reason = "the reader guard field is only swapped so the old socket reader is aborted on rebuild; it is never read"
    )]
    async fn rebuild_within(&mut self, deadline: tokio::time::Instant) -> Result<(), String> {
        // The candidate carries its own tools-changed gate and connection
        // activity: its handshake advertises and tracks only on those, and a
        // failed candidate drops them without touching the live connection.
        let candidate_tools_changed = self.tools_changed.as_ref().map(ToolsChanged::renew_gate);
        let candidate_activity = std::sync::Arc::new(ConnectionActivity::default());
        let generation = dial_ws(
            &self.host,
            &self.url,
            &self.headers,
            &self.user_agent,
            &self.server,
            std::sync::Arc::clone(&candidate_activity),
            candidate_tools_changed.clone(),
        )
        .await?;
        // Handshake the fresh generation before installing it: a failed or
        // timed-out handshake drops this candidate (aborting its reader and
        // closing its socket) and leaves the current generation and its
        // rebuild flag untouched, so a later request can rebuild again.
        let mut candidate = WsClient {
            host: self.host.clone(),
            writer: Some(generation.writer),
            write_tasks: std::sync::Arc::new(std::sync::Mutex::new(Vec::new())),
            generation_live: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)),
            router: generation.router,
            _reader: generation.reader,
            next_id: 0,
            url: self.url.clone(),
            headers: self.headers.clone(),
            user_agent: self.user_agent.clone(),
            server: self.server.clone(),
            tools_changed: candidate_tools_changed,
            activity: candidate_activity,
            rebuild_ready: false,
            closed: false,
        };
        #[cfg(test)]
        rebuild_candidate_probe::observe(
            &self.server,
            std::sync::Arc::clone(&candidate.activity),
            std::sync::Arc::clone(&candidate.write_tasks),
        );
        // The handshake calls back into `request`, which rebuilds on a close;
        // the box ends that cycle in the future's type.
        Box::pin(candidate.handshake_within(Some(deadline))).await?;
        // Install the handshaken generation; the swapped-out reader guard
        // aborts the old reader and the old generation's stalled writes are
        // aborted, so the old socket closes when the candidate drops below.
        if let Ok(mut tasks) = self.write_tasks.lock() {
            for task in tasks.drain(..) {
                task.abort();
            }
        }
        std::mem::swap(&mut self.writer, &mut candidate.writer);
        std::mem::swap(&mut self.write_tasks, &mut candidate.write_tasks);
        std::mem::swap(&mut self.generation_live, &mut candidate.generation_live);
        std::mem::swap(&mut self.tools_changed, &mut candidate.tools_changed);
        std::mem::swap(&mut self.activity, &mut candidate.activity);
        std::mem::swap(&mut self.router, &mut candidate.router);
        std::mem::swap(&mut self._reader, &mut candidate._reader);
        std::mem::swap(&mut self.next_id, &mut candidate.next_id);
        std::mem::swap(&mut self.closed, &mut candidate.closed);
        std::mem::swap(&mut self.rebuild_ready, &mut candidate.rebuild_ready);
        candidate.activity.close();
        drop(candidate);
        Ok(())
    }

    /// Abandons the current socket generation after a stalled write: the
    /// generation's write tasks are aborted, the pending server-request asks
    /// are withdrawn before the reader is aborted and the router is closed (the
    /// reader's `PendingRequestAbortGuard` still covers a task-aborted reader),
    /// and the writer is dropped so the socket closes and later requests
    /// rebuild a fresh generation.
    #[allow(
        clippy::used_underscore_binding,
        reason = "the reader guard field is only aborted so the socket reader drops with the abandoned generation; it is never read"
    )]
    fn abandon_generation(&mut self) {
        self.generation_live.store(false, std::sync::atomic::Ordering::SeqCst);
        if let Ok(mut tasks) = self.write_tasks.lock() {
            for task in tasks.drain(..) {
                task.abort();
            }
        }
        self.activity.abort_server_requests();
        self._reader.abort();
        self.router.close(WS_CONNECTION_CLOSED);
        self.writer = None;
        self.closed = true;
    }

    /// One masked text frame, as a client must send. The frame is written
    /// whole on a task owning the writer guard, so a dropped caller future
    /// cannot tear it and a later write queues behind the same mutex. The
    /// task is tracked on the connection activity and this generation's write
    /// list; `deadline` bounds both the lock wait and the write. A deadline
    /// that expires while waiting for the writer mutex abandons the socket
    /// generation too, since the holder may be a stalled write. Once the
    /// spawned write task owns the guard, a write that outlives `deadline`,
    /// or whose caller future is dropped before the task completes, abandons
    /// the generation when the write had started and had not completed so
    /// the blocked write unblocks and the old write half closes; a completed
    /// write keeps its result and leaves the generation live.
    pub(crate) async fn send(
        &mut self,
        message: &Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<(), String> {
        let payload = json_bytes(message);
        let Some(writer) = self.writer.as_ref().map(std::sync::Arc::clone) else {
            return Err(WS_CONNECTION_CLOSED.to_owned());
        };
        let guard = match deadline {
            Some(deadline) => {
                let Ok(guard) = tokio::time::timeout_at(deadline, writer.lock_owned()).await else {
                    self.abandon_generation();
                    return Err(MCP_TIMEOUT_SENTENCE.to_owned());
                };
                guard
            }
            None => writer.lock_owned().await,
        };
        let progress = std::sync::Arc::new(WsWriteProgress::new());
        let task_progress = std::sync::Arc::clone(&progress);
        let task = tokio::spawn(async move {
            let mut writer = guard;
            if !task_progress.begin() {
                return Err(WS_CONNECTION_CLOSED.to_owned());
            }
            let result = writer.send(0x1, &payload).await;
            if result.is_ok() {
                task_progress.complete();
            }
            result
        });
        let abort = task.abort_handle();
        self.activity.track_abort_handle(abort.clone());
        if let Ok(mut tasks) = self.write_tasks.lock() {
            tasks.retain(|task| !task.is_finished());
            tasks.push(abort.clone());
        }
        let mut abort_on_drop = WsWriteAbortGuard {
            abort: Some(abort),
            progress: std::sync::Arc::clone(&progress),
            client: self,
        };
        let outcome = match deadline {
            Some(deadline) => tokio::time::timeout_at(deadline, task).await,
            None => Ok(task.await),
        };
        match outcome {
            Ok(Ok(result)) => {
                abort_on_drop.disarm();
                result
            }
            Ok(Err(join_error)) => {
                abort_on_drop.disarm();
                Err(join_error.to_string())
            }
            Err(_) => {
                if abort_on_drop.abandon() == Some(WsWriteSettlement::Completed) {
                    Ok(())
                } else {
                    Err(MCP_TIMEOUT_SENTENCE.to_owned())
                }
            }
        }
    }

    pub(crate) async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        self.request_within(method, params, None).await
    }

    /// One request bounded by `deadline` (default: one connection budget,
    /// `MCP_TIMEOUT`), covering the frame write and the response wait so a
    /// server that accepts the frame and never answers settles with the
    /// timeout sentence instead of wedging the caller.
    pub(crate) async fn request_within(
        &mut self,
        method: &str,
        params: Value,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, String> {
        let deadline = deadline
            .unwrap_or_else(|| tokio::time::Instant::now() + connect_budget(&self.host).duration);
        let id = self.next_id;
        self.next_id += 1;
        let mut body = json!({"jsonrpc": "2.0", "id": id, "method": method});
        if params.as_object().is_none_or(|params| !params.is_empty()) {
            body["params"] = params;
        }
        let body = DeepJson::new(body);
        match self.send(body.value(), Some(deadline)).await {
            Ok(()) => {}
            Err(error) if error == MCP_TIMEOUT_SENTENCE => return Err(error),
            Err(error) => {
                // A dead socket whose reader has closed the router fails the
                // write too; the flag keys on the router, not on the error
                // sentence, so every close shape fails the connect's end check.
                if self.router.is_closed() {
                    self.closed = true;
                }
                // A write on a socket the server destroyed is the reference's
                // transport close: rebuild behind the call, which answers the
                // close sentence (measured 2026-12-13, write-dead).
                if self.rebuild_ready {
                    let _ = self.rebuild_by(deadline).await;
                    return Err(WS_CONNECTION_CLOSED.to_owned());
                }
                return Err(error);
            }
        }
        match self.router.wait(&id.to_string(), Some(deadline)).await {
            Ok(message) => Ok(message),
            Err(error) => {
                // A deadline timeout leaves the socket alive; only the router's
                // own close flags the connection.
                if self.router.is_closed() {
                    self.closed = true;
                }
                // The reference's transport rebuilds itself on a close while
                // the in-flight request answers the close sentence (measured
                // 2026-12-13, close-call).
                if error == WS_CONNECTION_CLOSED && self.rebuild_ready {
                    let _ = self.rebuild_by(deadline).await;
                }
                Err(error)
            }
        }
    }

    /// The skills extension's concurrent `resources/read` batch, bounded by
    /// one deadline: every request is written first, then responses are
    /// collected by id; a close rebuilds behind the batch when it can.
    pub(crate) async fn read_skill_uris(
        &mut self,
        uris: &[String],
        deadline: tokio::time::Instant,
    ) -> Vec<Option<String>> {
        if uris.is_empty() {
            return Vec::new();
        }
        let ids: Vec<u64> = (0..uris.len())
            .map(|_| {
                let id = self.next_id;
                self.next_id += 1;
                id
            })
            .collect();
        for (id, uri) in ids.iter().zip(uris) {
            let body = json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": "resources/read",
                "params": {"uri": uri},
            });
            if self.send(&body, Some(deadline)).await.is_err() {
                if self.router.is_closed() {
                    self.closed = true;
                }
                if self.rebuild_ready {
                    let _ = self.rebuild_by(deadline).await;
                }
                return vec![None; uris.len()];
            }
        }
        let mut results: Vec<Option<Option<String>>> = vec![None; uris.len()];
        // Each still-pending response's slot in `results` and its router key.
        let mut pending: Vec<(usize, String)> =
            ids.iter().enumerate().map(|(slot, id)| (slot, id.to_string())).collect();
        while !pending.is_empty() {
            let keys: Vec<String> = pending.iter().map(|(_, key)| key.clone()).collect();
            let next = self.router.wait_any(&keys, Some(deadline)).await;
            match next {
                Ok(Some((position, message))) => {
                    let Some(&(slot, _)) = pending.get(position) else {
                        break;
                    };
                    pending.remove(position);
                    let text = called_result(&message)
                        .ok()
                        .and_then(|result| parse_skill_read_text(&result));
                    results[slot] = Some(text);
                }
                Ok(None) => break,
                Err(error) => {
                    // `wait_any` also answers a deadline timeout while the
                    // connection is alive, so the flag keys on the router's own
                    // close rather than on any error here.
                    if self.router.is_closed() {
                        self.closed = true;
                    }
                    if error == WS_CONNECTION_CLOSED && self.rebuild_ready {
                        let _ = self.rebuild_by(deadline).await;
                    }
                    break;
                }
            }
        }
        results.into_iter().map(Option::flatten).collect()
    }

    pub(crate) async fn notify(&mut self, method: &str) -> Result<(), String> {
        self.send(&json!({"jsonrpc": "2.0", "method": method}), None).await
    }

    pub(crate) async fn list_all(&mut self, method: &str) -> Vec<Value> {
        let deadline = Some(tokio::time::Instant::now() + connect_budget(&self.host).duration);
        list_all_walk(self, method, deadline).await
    }

    pub(crate) async fn handshake(&mut self) -> Result<Handshake, String> {
        self.handshake_within(None).await
    }

    async fn handshake_within(
        &mut self,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Handshake, String> {
        let init = self
            .request_within(
                "initialize",
                json!({
                    "protocolVersion": PROTOCOL_VERSION,
                    "capabilities": {"roots": {"listChanged": true}, "elicitation": {}},
                    "clientInfo": serde_json::from_str::<Value>(CLIENT_INFO).unwrap_or(Value::Null),
                }),
                deadline,
            )
            .await?;
        let Some(result) = init.get("result") else {
            if let Some(message) =
                init.get("error").and_then(|error| error.get("message")).and_then(Value::as_str)
            {
                return Err(message.to_owned());
            }
            return Err("initialize failed".to_owned());
        };
        if let Some(sentence) = initialize_result_failure(result) {
            return Err(sentence);
        }
        if let Some(tools_changed) = &self.tools_changed
            && let Some(capabilities) = result.get("capabilities")
        {
            tools_changed.advertise(capabilities);
        }
        let protocol_version =
            result.get("protocolVersion").and_then(Value::as_str).map(str::to_owned);
        let message = json!({"jsonrpc": "2.0", "method": "notifications/initialized"});
        match deadline {
            Some(deadline) => {
                self.send(&message, Some(deadline)).await?;
            }
            None => self.notify("notifications/initialized").await?,
        }
        let capabilities = result.get("capabilities").cloned().unwrap_or(Value::Null);
        let tools = if tools_capability_advertised(&capabilities) {
            match deadline {
                Some(deadline) => list_all_walk(self, "tools/list", Some(deadline)).await,
                None => self.list_all("tools/list").await,
            }
        } else {
            Vec::new()
        };
        let resource_rows = if capability_advertised(&capabilities, "resources") {
            fetch_resource_rows(self, deadline).await
        } else {
            None
        };
        let prompts = if capability_advertised(&capabilities, "prompts") {
            match deadline {
                Some(deadline) => list_all_walk(self, "prompts/list", Some(deadline)).await,
                None => self.list_all("prompts/list").await,
            }
        } else {
            Vec::new()
        };
        if self.closed {
            return Err(WS_CONNECTION_CLOSED.to_owned());
        }
        self.rebuild_ready = true;
        Ok(Handshake {
            tools,
            prompts,
            resource_rows,
            instructions: result.get("instructions").and_then(Value::as_str).map(str::to_owned),
            server_info: result.get("serverInfo").cloned(),
            resources: capability_advertised(&capabilities, "resources"),
            protocol_version,
            capabilities,
            skills: Vec::new(),
        })
    }

    pub(crate) async fn call_tool(
        &mut self,
        tool: &str,
        arguments: &Value,
        tool_use_id: Option<&str>,
        activity: Option<std::sync::Arc<CallActivity>>,
        replay: Option<&InputRequiredReplay>,
    ) -> Result<Value, ToolCallError> {
        let _call = self.activity.call_watchdog();
        let progress_token = self.next_id;
        if let Some(activity) = activity.as_ref() {
            activity.set_request_id(progress_token);
            if let Some(writer) = &self.writer {
                activity.set_cancel_handle(ws_cancel_handle(
                    std::sync::Arc::clone(writer),
                    std::sync::Arc::clone(&self.activity),
                    std::sync::Arc::clone(&self.write_tasks),
                    std::sync::Arc::clone(&self.generation_live),
                ));
            }
        }
        let params = call_params_with_replay(tool, arguments, tool_use_id, progress_token, replay);
        let deadline = activity
            .as_ref()
            .and_then(|activity| activity.deadline())
            .or_else(|| Some(tokio::time::Instant::now() + connect_budget(&self.host).duration));
        let _watch =
            activity.map(|activity| self.activity.watch(&progress_token.to_string(), activity));
        let response = self
            .request_within("tools/call", params, deadline)
            .await
            .map_err(ToolCallError::message)?;
        called_tool_result(&response)
    }
}

/// Phase of the spawned whole-frame write task. The mutex serializes the
/// task's `Unstarted -> Started -> Completed` progress against a caller's
/// abandonment, so a first poll the runtime admitted before an abort still
/// observes `Abandoned` instead of writing, and a completed write is never
/// mistaken for a stalled one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WsWritePhase {
    /// The task has not started writing.
    Unstarted,
    /// The task claimed the write and is inside `writer.send`.
    Started,
    /// The whole frame was written.
    Completed,
    /// A dropping or timed-out caller abandoned the write before completion.
    Abandoned,
}

/// The write state a settled abandonment found and the generation action it
/// requires.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WsWriteSettlement {
    /// The task had not started: aborting it keeps its admitted first poll
    /// from writing, and the generation stays live.
    Unstarted,
    /// The write had started and had not completed: the generation is
    /// abandoned so the blocked writer guard drops with the old socket.
    Started,
    /// The whole frame was already written: the write keeps its result and
    /// the generation stays live.
    Completed,
}

/// Phase-guarded progress of one spawned ws write task.
struct WsWriteProgress {
    phase: std::sync::Mutex<WsWritePhase>,
}

impl WsWriteProgress {
    fn new() -> Self {
        Self { phase: std::sync::Mutex::new(WsWritePhase::Unstarted) }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, WsWritePhase> {
        self.phase.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Claims the write for the spawned task: false once a caller abandoned it
    /// before this first poll, so the task exits without writing.
    fn begin(&self) -> bool {
        let mut phase = self.lock();
        if *phase == WsWritePhase::Abandoned {
            return false;
        }
        *phase = WsWritePhase::Started;
        true
    }

    /// Records that the whole frame was written; an abandoned write stays
    /// abandoned so the caller's settlement stands.
    fn complete(&self) {
        let mut phase = self.lock();
        if *phase == WsWritePhase::Started {
            *phase = WsWritePhase::Completed;
        }
    }

    /// Settles an abandonment and reports the state it found: only a started,
    /// uncompleted write abandons the generation, while an unstarted one wrote
    /// nothing and a completed one already sent its frame.
    fn settle_abandonment(&self) -> WsWriteSettlement {
        let mut phase = self.lock();
        match *phase {
            WsWritePhase::Unstarted => {
                *phase = WsWritePhase::Abandoned;
                WsWriteSettlement::Unstarted
            }
            WsWritePhase::Started => {
                *phase = WsWritePhase::Abandoned;
                WsWriteSettlement::Started
            }
            WsWritePhase::Completed => WsWriteSettlement::Completed,
            // An earlier settlement already made the generation decision.
            WsWritePhase::Abandoned => WsWriteSettlement::Unstarted,
        }
    }
}

/// Aborts the spawned ws write task when the awaiting future is dropped before
/// the task completes, unless the completion path disarmed it. The phase
/// settles before the abort so an admitted first poll sees the abandonment,
/// and the socket generation is abandoned when the write had started and had
/// not completed.
struct WsWriteAbortGuard<'a> {
    abort: Option<tokio::task::AbortHandle>,
    progress: std::sync::Arc<WsWriteProgress>,
    client: &'a mut WsClient,
}

impl WsWriteAbortGuard<'_> {
    fn disarm(&mut self) {
        self.abort = None;
    }

    /// Settles the phase, aborts the task, and abandons the generation when
    /// the write had started and had not completed; returns the settled
    /// state, or `None` when already disarmed.
    fn abandon(&mut self) -> Option<WsWriteSettlement> {
        let abort = self.abort.take()?;
        let settlement = self.progress.settle_abandonment();
        abort.abort();
        if settlement == WsWriteSettlement::Started {
            self.client.abandon_generation();
        }
        Some(settlement)
    }
}

impl Drop for WsWriteAbortGuard<'_> {
    fn drop(&mut self) {
        let _ = self.abandon();
    }
}

/// A test seam that hands a rebuild candidate's own activity and write-task
/// list to an armed observer before its handshake runs, so a test can plant a
/// parked tracked write task and assert a failed candidate aborts it and
/// closes only its own activity. The hook names the ws server whose candidate
/// it observes so another server's rebuild cannot claim it, and armers are
/// serialized so concurrent tests cannot overwrite one another's hook.
#[cfg(test)]
pub(crate) mod rebuild_candidate_probe {
    use std::sync::{Arc, Mutex, PoisonError};

    use crate::call::ConnectionActivity;

    type Hook =
        Box<dyn FnOnce(Arc<ConnectionActivity>, Arc<Mutex<Vec<tokio::task::AbortHandle>>>) + Send>;

    static HOOK: Mutex<Option<(String, Hook)>> = Mutex::new(None);
    static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// Arms `hook` for rebuild candidates of `server`; restores the previous
    /// hook on drop.
    pub(crate) async fn arm(
        server: &str,
        hook: impl FnOnce(Arc<ConnectionActivity>, Arc<Mutex<Vec<tokio::task::AbortHandle>>>)
        + Send
        + 'static,
    ) -> Armed {
        let serial = SERIAL.lock().await;
        let previous = HOOK
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .replace((server.to_owned(), Box::new(hook)));
        Armed { _serial: serial, previous }
    }

    pub(crate) struct Armed {
        _serial: tokio::sync::MutexGuard<'static, ()>,
        previous: Option<(String, Hook)>,
    }

    impl Drop for Armed {
        fn drop(&mut self) {
            *HOOK.lock().unwrap_or_else(PoisonError::into_inner) = self.previous.take();
        }
    }

    pub(crate) fn observe(
        server: &str,
        activity: Arc<ConnectionActivity>,
        write_tasks: Arc<Mutex<Vec<tokio::task::AbortHandle>>>,
    ) {
        let mut slot = HOOK.lock().unwrap_or_else(PoisonError::into_inner);
        if slot.as_ref().is_none_or(|(key, _)| key != server) {
            return;
        }
        let hook = slot.take().map(|(_, hook)| hook);
        drop(slot);
        if let Some(hook) = hook {
            hook(activity, write_tasks);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{WsWriteProgress, WsWriteSettlement};

    #[test]
    fn a_ws_write_abandoned_before_starting_writes_nothing_and_leaves_the_generation_live() {
        let progress = WsWriteProgress::new();
        assert_eq!(progress.settle_abandonment(), WsWriteSettlement::Unstarted);
        assert!(
            !progress.begin(),
            "an admitted first poll sees the abandonment and exits without writing"
        );
    }

    #[test]
    fn a_ws_write_abandoned_after_starting_requires_abandoning_the_generation() {
        let progress = WsWriteProgress::new();
        assert!(progress.begin(), "the first poll claims the write");
        assert_eq!(progress.settle_abandonment(), WsWriteSettlement::Started);
    }

    #[test]
    fn a_ws_write_abandoned_after_completing_leaves_the_generation_live() {
        let progress = WsWriteProgress::new();
        assert!(progress.begin(), "the first poll claims the write");
        progress.complete();
        assert_eq!(progress.settle_abandonment(), WsWriteSettlement::Completed);
    }
}
