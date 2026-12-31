//! The MCP resource tool surface: the resource tool constants and schemas (the
//! three glue tools' entries plus `RefreshMcpTools` and `WaitForMcpServers`),
//! the `McpHost` resource lookups and reads the glue handlers drive, and the
//! resource blob save path.

use std::path::Path;

use serde_json::{Map, Value, json};

use crate::client::{
    Client, InputRequiredError, lock_client_until, request_full_with_input_required,
};
use crate::config::{McpHost, connect_budget};
use crate::host::Host;
use crate::list::fetch_resource_rows;
use crate::support::{base64_decode, byte_size, clone_deep, persisted_extension, persisted_suffix};
use crate::tools::{matching_servers, server_declares_directory_read};
use crate::transport::stdio::{
    PROMPT_REQUEST_TIMEOUT, legacy_read_resource_result_schema, modern_read_resource_result_schema,
    modern_result_envelope_failure, result_schema_failure,
};
use crate::transport::{ConnectionStatus, McpServer};

/// The matched resource-server result for a resource tool: the resolved
/// server name and its live client when it has one.
pub(crate) struct MatchedResourceServer {
    name: String,
    client: Option<std::sync::Arc<tokio::sync::Mutex<Client>>>,
    directory_read: bool,
}

impl McpHost {
    /// Whether any connected server advertised the `resources` capability.
    pub fn resources_available(&self) -> bool {
        self.read_servers()
            .iter()
            .any(|server| server.status == ConnectionStatus::Connected && server.resources)
    }

    /// The three resource tool schemas when a resources-capable server is
    /// connected; a tools-only server does not get them (measured 2026-11-26).
    pub fn resource_tool_schemas(&self) -> Vec<Value> {
        if self.resources_available() { resource_tool_schemas() } else { Vec::new() }
    }

    /// The three resource tool names when a resources-capable server is
    /// connected, for the init event.
    pub fn resource_tool_names(&self) -> Vec<String> {
        if self.resources_available() {
            RESOURCE_TOOL_NAMES.iter().map(|name| (*name).to_owned()).collect()
        } else {
            Vec::new()
        }
    }

    /// The reference's not-found sentence: every registered server's name in
    /// registry order, whatever its status.
    pub(crate) fn server_not_found_sentence(servers: &[McpServer], server: &str) -> String {
        let names: Vec<&str> = servers.iter().map(|entry| entry.name.as_str()).collect();
        format!("Server \"{server}\" not found. Available servers: {}", names.join(", "))
    }

    /// The reference's resource-server lookup: the server a
    /// `ReadMcpResource*` tool names, looked up across every registered entry
    /// (exact name first, then the normalized wire form) before the connected
    /// check. An unregistered
    /// name answers the not-found sentence, a registered but disconnected
    /// server `Server "<name>" is not connected`, and a connected server
    /// without the `resources` capability `Server "<name>" does not support
    /// resources` (measured 2026-12-22).
    pub(crate) fn matched_resource_server(
        &self,
        server: &str,
    ) -> Result<MatchedResourceServer, String> {
        let servers = self.read_servers();
        let Some(entry) = matching_servers(&servers, server).into_iter().next() else {
            return Err(Self::server_not_found_sentence(&servers, server));
        };
        if !matches!(entry.status, ConnectionStatus::Connected | ConnectionStatus::Cached) {
            return Err(format!("Server \"{}\" is not connected", entry.name));
        }
        if !entry.resources {
            return Err(format!("Server \"{}\" does not support resources", entry.name));
        }
        Ok(MatchedResourceServer {
            name: entry.name.clone(),
            client: entry.client.clone(),
            directory_read: server_declares_directory_read(&entry.capabilities),
        })
    }

    /// `ListMcpResourcesTool`: every targeted server's resources, each with a
    /// `server` field appended, merged in server order (measured 2026-11-26).
    /// The rows come from the connect-time `resources/list` memo, so the tool
    /// sends no second request (measured 2026-11-30: the reference lists once
    /// per server); a server whose connect-time listing left no memo is
    /// re-listed here, as the reference's cache-miss refetch is, and a failed
    /// listing answers nothing for that server. The value is the tool's data:
    /// the transcript records this array as `toolUseResult` and the result
    /// block renders it as compact JSON (measured 2026-11-30).
    pub async fn list_resources_value(&self, server: Option<&str>) -> Result<Value, String> {
        /// One server the tool answers for: its name, whether it advertised
        /// `resources`, its live client (for a cache miss) and the
        /// connect-time memo.
        type ResourceTarget =
            (String, bool, Option<std::sync::Arc<tokio::sync::Mutex<Client>>>, Option<Vec<Value>>);
        // The reference's empty-server check: an empty server string is
        // falsy, so `server: ""` lists every server (measured 2026-12-22).
        let server = server.filter(|name| !name.is_empty());
        let targets: Vec<ResourceTarget> = {
            let servers = self.read_servers();
            let chosen: Vec<&McpServer> = match server {
                None => servers.iter().collect(),
                Some(wanted) => {
                    // The reference matches the registered name first, then
                    // falls back to the normalized wire form (measured
                    // 2026-12-02: `plugin:res:<server>` and its
                    // `plugin_res_<server>` spelling name the same server),
                    // against every registered entry - a registered but
                    // disconnected server matches and contributes no rows
                    // rather than the not-found sentence (measured
                    // 2026-12-22: `ListMcpResourcesTool {"server":"dead"}`
                    // on a failed `dead` returns `[]`).
                    let matched = matching_servers(&servers, wanted);
                    if matched.is_empty() {
                        return Err(Self::server_not_found_sentence(&servers, wanted));
                    }
                    matched
                }
            };
            chosen
                .into_iter()
                .filter(|entry| entry.status == ConnectionStatus::Connected)
                .map(|entry| {
                    (
                        entry.name.clone(),
                        entry.resources,
                        entry.client.clone(),
                        entry
                            .resource_rows
                            .as_ref()
                            .map(|rows| rows.iter().map(clone_deep).collect()),
                    )
                })
                .collect()
        };
        let mut merged = Vec::new();
        for (name, advertised, client, memo) in targets {
            // A server that never advertised `resources` contributes nothing
            // and is never asked (measured 2026-11-30); a named one still
            // answers `[]` rather than the not-found sentence, as the
            // reference's per-server filter does.
            if !advertised {
                continue;
            }
            let resources = match (memo, client) {
                (Some(rows), _) => rows,
                (None, Some(client)) => {
                    // The reference's cache-miss refetch is its listing loop:
                    // paginated, capped at twenty pages and retried on the
                    // 250/500/1000 ms ladder; a success is memoised, a failure
                    // leaves the entry dropped. One connect budget bounds both
                    // the client lock wait and the listing, so a server that
                    // accepts resources/list and never answers releases the
                    // lock at the timeout instead of blocking every other
                    // request to it.
                    let deadline =
                        tokio::time::Instant::now() + connect_budget(&self.host).duration;
                    let rows = tokio::time::timeout_at(deadline, async {
                        let mut guard = client.lock().await;
                        fetch_resource_rows(&mut *guard, Some(deadline)).await
                    })
                    .await
                    .unwrap_or(None);
                    if let Some(rows) = &rows
                        && let Some(entry) =
                            self.write_servers().iter_mut().find(|entry| entry.name == name)
                    {
                        entry.resource_rows = Some(rows.iter().map(clone_deep).collect());
                    }
                    rows.unwrap_or_default()
                }
                (None, None) => Vec::new(),
            };
            for resource in &resources {
                // The reference projects each resource to the MCP resource
                // schema's declared key order and drops every other field
                // (measured 2026-12-22: an unknown key is dropped, the
                // declared keys ride in their schema order, and an absent one
                // is omitted).
                let mut row = serde_json::Map::new();
                for key in [
                    "name",
                    "title",
                    "icons",
                    "uri",
                    "description",
                    "mimeType",
                    "size",
                    "annotations",
                    "_meta",
                ] {
                    if let Some(value) = resource.get(key) {
                        row.insert(key.to_owned(), clone_deep(value));
                    }
                }
                row.insert("server".to_owned(), json!(name));
                merged.push(Value::Object(row));
            }
        }
        Ok(Value::Array(merged))
    }

    /// `ReadMcpResourceTool`: the server's `resources/read` result projected
    /// to `{contents:[...]}`; a not-found resource answers a data object whose
    /// `error` carries the refresh sentence, which the result block renders as
    /// its text (measured 2026-12-01: the reference records
    /// `{"contents":[],"error":...}` and streams the bare sentence). A modern-era
    /// `input_required` result is fulfilled through the server-request
    /// handlers and the read re-sent with `inputResponses`/`requestState` (up
    /// to 10 re-sends); embedded elicitations need
    /// [`crate::elicitation::install_elicitation_context`] installed first (otherwise they answer
    /// `cancel`).
    pub async fn read_resource_value(
        &self,
        server: &str,
        uri: &str,
        cwd: &Path,
        session_id: &str,
    ) -> Result<Value, String> {
        // The reference's resource-server lookup runs against every
        // registered entry (exact name first, then the normalized wire form); an
        // unregistered name is the not-found sentence, a registered but
        // disconnected server is `Server "<name>" is not connected`, and a
        // connected server without the `resources` capability is `Server
        // "<name>" does not support resources` (measured 2026-12-22: a failed
        // `dead` answers the not-connected sentence, not not-found and not a
        // dial).
        let MatchedResourceServer { name: registered, client, directory_read } =
            self.matched_resource_server(server)?;
        let Some(client) = client else {
            return Err(format!("Server \"{registered}\" is not connected"));
        };
        let modern = {
            let deadline = tokio::time::Instant::now() + PROMPT_REQUEST_TIMEOUT;
            let guard = lock_client_until(&client, deadline)
                .await
                .map_err(InputRequiredError::into_message)?;
            guard.modern_protocol()
        };
        let mut response = request_full_with_input_required(
            &self.host,
            &client,
            &registered,
            "resources/read",
            Some(json!({"uri": uri})),
            PROMPT_REQUEST_TIMEOUT,
        )
        .await
        .map_err(InputRequiredError::into_message)?;
        if response.get("error").is_none() {
            let result = response
                .get_mut("result")
                .map(Value::take)
                .ok_or_else(|| "the request failed".to_owned())?;
            let host = self.host.clone();
            let cwd = cwd.to_path_buf();
            let session_id = session_id.to_owned();
            return tokio::task::spawn_blocking(move || {
                Self::read_resource_data(&host, &result, modern, &registered, &cwd, &session_id)
            })
            .await
            .map_err(|error| error.to_string())?;
        }
        let Some(error) = response.get("error") else {
            return Err("the request failed".to_owned());
        };
        // The reference classifies the server's error by its JSON-RPC code: a
        // -32601 MethodNotFound answers the advertised-but-unimplemented
        // sentence as a success data object (measured 2026-12-01).
        if error.get("code").and_then(Value::as_i64) == Some(-32601) {
            return Ok(json!({
                "contents": [],
                "error": format!(
                    "Server \"{registered}\" advertises resource support but does not implement resource reads."
                ),
            }));
        }
        let message = error.get("message").and_then(Value::as_str).unwrap_or_default();
        // The refresher sentence rides in the data object's `error` field;
        // the row records the object and the block renders the sentence.
        // The reference classifies a not-found resource by the JSON-RPC code
        // (ResourceNotFound -32002, InvalidParams -32602), never by the
        // message text.
        if matches!(error.get("code").and_then(Value::as_i64), Some(-32002 | -32602)) {
            // The reference's invalidateMcpResourceListCaches(m): a not-found
            // read drops this server's cached listing so the next
            // ListMcpResourcesTool re-lists it.
            if let Some(entry) =
                self.write_servers().iter_mut().find(|entry| entry.name == registered)
            {
                entry.discard_resource_rows();
            }
            let hint = if directory_read {
                " If the URI is a directory resource, use ReadMcpResourceDirTool instead."
            } else {
                ""
            };
            return Ok(json!({
                "contents": [],
                "error": format!(
                    "Resource not found: {uri} \u{2014} it may have been deleted or the URI is stale. Re-run ListMcpResourcesTool to refresh.{hint}"
                ),
            }));
        }
        Err(message.to_owned())
    }

    /// `ReadMcpResourceDirTool`: the reference's resource-server lookup runs
    /// before its compiled-out disabled sentence (measured 2026-12-22): the not-found
    /// sentence, `Server "<name>" is not connected` and `Server "<name>"
    /// does not support resources` all precede the data object carrying the
    /// disabled sentence, which only a connected resources-capable server
    /// reaches.
    pub fn read_resource_dir_value(&self, server: &str) -> Result<Value, String> {
        self.matched_resource_server(server)?;
        Ok(json!({
            "resources": [],
            "error": RESOURCE_DIR_DISABLED,
        }))
    }

    /// The reference's `ReadResourceResultSchema` check and per-content
    /// projection (measured 2026-12-03): on a modern-era connection the
    /// result decodes `resultType` and then validates the 2026-07-28 schema
    /// (`ttlMs`, `cacheScope` and the content union); the legacy era
    /// validates `contents` against the same content union and ignores
    /// `resultType`. A shape that fails is the tool's own error, carrying the
    /// reference's sentence (the zod issue array pretty-printed) - and every
    /// content becomes `{uri,mimeType?,text}` for a text content,
    /// `{uri,mimeType?}` for a content that carries no string blob, or a
    /// saved blob named by `blobSavedTo` with the size-bearing sentence as
    /// its text.
    pub(crate) fn read_resource_data(
        host: &Host,
        result: &Value,
        modern: bool,
        server: &str,
        cwd: &Path,
        session_id: &str,
    ) -> Result<Value, String> {
        #[cfg(test)]
        crate::control::staged::offload_probe::fire(server);
        if !result.is_object() {
            return Err("Invalid result for resources/read: not an object".to_owned());
        }
        if modern && let Some(reason) = modern_result_envelope_failure("resources/read", result) {
            return Err(reason);
        }
        let schema = if modern {
            modern_read_resource_result_schema()
        } else {
            legacy_read_resource_result_schema()
        };
        if let Some(reason) = result_schema_failure("resources/read", &schema, result) {
            return Err(reason);
        }
        let contents =
            result.get("contents").and_then(Value::as_array).cloned().unwrap_or_default();
        let projected: Vec<Value> = contents
            .iter()
            .enumerate()
            .map(|(index, content)| {
                Self::project_resource_content(host, content, server, index, cwd, session_id)
            })
            .collect();
        Ok(json!({ "contents": projected }))
    }

    /// One read content's projection: a content carrying `text` keeps it, an
    /// absent or non-string blob keeps only the identity, and a string blob is
    /// saved to the session's tool-results directory (measured 2026-12-03).
    pub(crate) fn project_resource_content(
        host: &Host,
        content: &Value,
        server: &str,
        index: usize,
        cwd: &Path,
        session_id: &str,
    ) -> Value {
        let mut row = Map::new();
        row.insert("uri".to_owned(), content.get("uri").cloned().unwrap_or(Value::Null));
        if let Some(mime_type) = content.get("mimeType") {
            row.insert("mimeType".to_owned(), mime_type.clone());
        }
        // A content carrying `text` takes the text arm even when a blob rides
        // along.
        if let Some(text) = content.get("text") {
            row.insert("text".to_owned(), text.clone());
            return Value::Object(row);
        }
        let Some(blob) = content.get("blob").and_then(Value::as_str) else {
            return Value::Object(row);
        };
        // The local branch: the decoded bytes are written under a
        // `mcp-resource-<ms>-<index>-<rand>.<ext>` name.
        let Ok(bytes) = base64_decode(blob) else {
            return Value::Object(row);
        };
        let mime_type = content.get("mimeType").and_then(Value::as_str).unwrap_or_default();
        match Self::save_resource_blob(host, cwd, session_id, mime_type, index, &bytes) {
            Ok((path, size)) => {
                let shown = if mime_type.is_empty() { "unknown type" } else { mime_type };
                let uri = content.get("uri").and_then(Value::as_str).unwrap_or_default();
                row.insert("blobSavedTo".to_owned(), json!(path));
                row.insert(
                    "text".to_owned(),
                    json!(format!(
                        "[Resource from {server} at {uri}] Binary content ({shown}, {}) saved to {path}",
                        byte_size(size),
                    )),
                );
            }
            Err(error) => {
                row.insert(
                    "text".to_owned(),
                    json!(format!("Binary content could not be saved to disk: {error}")),
                );
            }
        }
        Value::Object(row)
    }

    /// The local branch for a resource blob: writes the bytes under the
    /// session's tool-results directory as `mcp-resource-<ms>-<index>-<rand>.<ext>`
    /// and answers the path with its byte size. Stale resource blobs in the
    /// directory are pruned best-effort before the write.
    pub(crate) fn save_resource_blob(
        host: &Host,
        cwd: &Path,
        session_id: &str,
        content_type: &str,
        index: usize,
        bytes: &[u8],
    ) -> Result<(String, u64), String> {
        let dir = host
            .session()
            .tool_results_dir(cwd, session_id)
            .ok_or_else(|| "no tool-results directory".to_owned())?;
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        sweep_stale_resource_blobs(&dir);
        let millis = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|duration| duration.as_millis())
            .unwrap_or_default();
        let name = format!(
            "mcp-resource-{millis}-{index}-{}.{}",
            persisted_suffix(),
            persisted_extension(content_type),
        );
        let path = dir.join(name);
        std::fs::write(&path, bytes).map_err(|error| error.to_string())?;
        Ok((path.to_string_lossy().into_owned(), bytes.len() as u64))
    }
}

/// Resource blobs older than two days are pruned on each save. Only regular
/// files named `mcp-resource-*` are touched; other tool results stay.
const RESOURCE_BLOB_STALE_SECS: u64 = 2 * 24 * 60 * 60;

/// The saved resource blob name prefix.
const RESOURCE_BLOB_PREFIX: &str = "mcp-resource-";

/// Best-effort prune of stale `mcp-resource-*` blobs in the tool-results
/// directory, bounded to files older than two days and named with the prefix;
/// a failure to read the directory or remove an entry never fails the save.
fn sweep_stale_resource_blobs(dir: &Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let Some(cutoff) = std::time::SystemTime::now()
        .checked_sub(std::time::Duration::from_secs(RESOURCE_BLOB_STALE_SECS))
    else {
        return;
    };
    for entry in entries.flatten() {
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if !file_type.is_file() {
            continue;
        }
        let name_os = entry.file_name();
        let Some(name) = name_os.to_str() else {
            continue;
        };
        if !name.starts_with(RESOURCE_BLOB_PREFIX) {
            continue;
        }
        let Ok(metadata) = entry.metadata() else {
            continue;
        };
        let Ok(modified) = metadata.modified() else {
            continue;
        };
        if modified >= cutoff {
            continue;
        }
        let _ = std::fs::remove_file(entry.path());
    }
}

/// The three MCP resource tools' names.
pub const RESOURCE_TOOL_NAMES: [&str; 3] =
    ["ListMcpResourcesTool", "ReadMcpResourceDirTool", "ReadMcpResourceTool"];

/// `ReadMcpResourceDirTool`'s answer in this build: the reference advertises
/// the tool but its directory-listing support is compiled out (measured
/// 2026-11-26).
pub const RESOURCE_DIR_DISABLED: &str = "Directory listing is not enabled in this build.";

/// `RefreshMcpTools`' advertised entry, texts and schema copied from the
/// reference's snapshot (measured 2026-11-28).
pub fn refresh_mcp_tools_schema() -> Value {
    json!({
        "name": "RefreshMcpTools",
        "description": "Re-query the tool lists of connected MCP servers and update the available tools.\n\nReturns one entry per server: the server name, refresh status, current tool count, and which tool names were added or removed relative to what was previously available. Servers that are not currently connected are reported as not_connected (this tool never dials or re-dials connections \u{2014} it only re-reads the tool list over the existing connection).\n\nParameters:\n- server (optional): The name of a specific MCP server to refresh. If not provided, all connected servers are refreshed.\n",
        "input_schema": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "server": {
                    "description": "Optional server name: refresh only this server. Omit to refresh all connected servers.",
                    "type": "string"
                }
            },
            "additionalProperties": false
        }
    })
}

/// `WaitForMcpServers`' advertised entry (measured 2026-11-28).
pub fn wait_for_mcp_servers_schema() -> Value {
    json!({
        "name": "WaitForMcpServers",
        "description": "Wait for MCP servers that are still connecting and whose tools are not\nyet in your tool list. Pass `servers` to wait for specific ones, or omit\nit to wait for all pending servers (once none is pending, a call without\n`servers` reports any server that failed to connect or is not configured).\n\nIf the user's request needs tools from a still-connecting server, call this\ntool to wait for it. Once it connects, its tools will be added to your tool\nlist and you can use them directly. Returns ready=true when servers are\nready, ready=false if they failed to connect, need authentication, or are\ndisabled.\n\nYou do not need to ask the user for confirmation to use this tool.",
        "input_schema": {
            "$schema": "https://json-schema.org/draft/2020-12/schema",
            "type": "object",
            "properties": {
                "servers": {
                    "description": "Server names to wait for (default: all pending)",
                    "type": "array",
                    "items": {"type": "string"}
                }
            },
            "additionalProperties": false
        }
    })
}

/// The three resource tool schemas, verbatim from the reference's wire list
/// (measured 2026-11-26).
pub fn resource_tool_schemas() -> Vec<Value> {
    vec![
        json!({
            "name": "ListMcpResourcesTool",
            "description": "\nList available resources from configured MCP servers.\nEach returned resource will include all standard MCP resource fields plus a 'server' field \nindicating which server the resource belongs to.\n\nParameters:\n- server (optional): The name of a specific MCP server to get resources from. If not provided,\n  resources from all servers will be returned.\n",
            "input_schema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "server": {
                        "description": "Optional server name to filter resources by",
                        "type": "string",
                    },
                },
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "ReadMcpResourceDirTool",
            "description": "\nList the direct children of a directory resource on an MCP server (`resources/directory/read`).\n\nParameters:\n- server (required): The name of the MCP server to read from\n- uri (required): The URI of the directory resource\n\nThe listing is not recursive. Each entry carries its own `uri`; subdirectories appear with mimeType \"inode/directory\" \u{2014} call this tool again on a subdirectory's `uri` to descend.\n\nOnly usable against a server that has declared support for directory listing; other servers return an error.\n",
            "input_schema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "server": {
                        "type": "string",
                        "description": "The MCP server name",
                    },
                    "uri": {
                        "type": "string",
                        "description": "The directory resource URI to list",
                    },
                },
                "required": ["server", "uri"],
                "additionalProperties": false,
            },
        }),
        json!({
            "name": "ReadMcpResourceTool",
            "description": "\nReads a specific resource from an MCP server, identified by server name and resource URI.\n\nParameters:\n- server (required): The name of the MCP server from which to read the resource\n- uri (required): The URI of the resource to read\n",
            "input_schema": {
                "$schema": "https://json-schema.org/draft/2020-12/schema",
                "type": "object",
                "properties": {
                    "server": {
                        "type": "string",
                        "description": "The MCP server name",
                    },
                    "uri": {
                        "type": "string",
                        "description": "The resource URI to read",
                    },
                },
                "required": ["server", "uri"],
                "additionalProperties": false,
            },
        }),
    ]
}
