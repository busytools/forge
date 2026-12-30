//! Paginated list walks over every transport: the `ResourceListSource` and
//! `ListSource` traits, their per-client impls, the retry-classified failure
//! kinds and the shared `gn`/`_listAllPages` walks.

use std::collections::HashSet;
use std::time::Duration;

use serde_json::{Value, json};

use crate::client::Client;
use crate::config::MCP_TIMEOUT_SENTENCE;
use crate::support::json_text;
use crate::transport::remote::{
    MAX_MCP_ENTRIES, MAX_MCP_PAGES, MODERN_LIST_MAX_PAGES, RemoteClient, TOOL_LIST_RETRY_DELAYS_MS,
    exclude_invalid_x_mcp_header_tools,
};
use crate::transport::schema::{
    ListPageFailure, enveloped_params, modern_list_result_failure, parse_tools_page,
    prompt_entry_valid, resource_list_result_failure, retryable_error_code,
};
use crate::transport::stdio::StdioClient;
use crate::transport::{WS_CONNECTION_CLOSED, WsClient};

/// How one client answers a `resources/list` page, so the shared fetch below
/// runs over every transport (the reference's `gn` over the reference SDK
/// client).
/// A failed page keeps its classification, because the reference's `an`
/// retries different failure kinds differently.
pub(crate) trait ResourceListSource {
    async fn resource_list_page(
        &mut self,
        cursor: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, ListFailureKind>;

    /// Whether the connection negotiated the 2026-07-28 era, whose list
    /// results carry the cache envelope and modern element schemas.
    fn modern_era(&self) -> bool {
        false
    }
}

/// The reference v2 runtime's `an` classification for one failed list page
/// (`chunk-s9b7tyzh.js`): transport failures retry, a timeout or an HTTP 4xx
/// does not, and a JSON-RPC protocol error retries unless its code is
/// terminal. The reference SDK's client-side pagination cap
/// (`ListPaginationExceeded`) is terminal too.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ListFailureKind {
    /// A transport failure other than a timeout: retried.
    Transport,
    /// A request timeout (the reference's DOMException `TimeoutError` /
    /// `Xo(RequestTimeout)`): terminal.
    Timeout,
    /// A non-2xx HTTP answer: 4xx terminal, everything else retried.
    Http(u16),
    /// A JSON-RPC error answer, carrying its code when it has one.
    JsonRpc(Option<i64>),
    /// A result that failed the schema validation (`InvalidResult`): retried.
    Schema,
    /// The connection is gone: the reference's `cn` stops retrying a dead
    /// transport.
    Closed,
    /// The reference SDK's `ListPaginationExceeded`: the `_listAllPages` walk
    /// hit its `_listMaxPages` bound with an unvisited cursor still waiting,
    /// so the whole listing is discarded and never retried.
    PaginationExceeded,
}

impl ListFailureKind {
    pub(crate) fn retryable(self) -> bool {
        match self {
            Self::Transport | Self::Schema => true,
            Self::Timeout | Self::Closed | Self::PaginationExceeded => false,
            Self::Http(status) => !(400..500).contains(&status),
            Self::JsonRpc(code) => code.is_none_or(retryable_error_code),
        }
    }
}

/// A transport error's classification: the timeout sentence `until` answers is
/// terminal for a list page, unlike the other transport failures.
pub(crate) fn classify_transport_error(error: &str) -> ListFailureKind {
    if error == MCP_TIMEOUT_SENTENCE {
        ListFailureKind::Timeout
    } else {
        ListFailureKind::Transport
    }
}

/// A WebSocket list page error: a closed connection is terminal for the walk
/// (the reference's `cn`), a request timeout is terminal as on every other
/// transport, and every other failure retries.
pub(crate) fn ws_list_failure(error: &str) -> ListFailureKind {
    if error == WS_CONNECTION_CLOSED {
        ListFailureKind::Closed
    } else if error == MCP_TIMEOUT_SENTENCE {
        ListFailureKind::Timeout
    } else {
        ListFailureKind::Transport
    }
}

/// A remote request that failed before delivering a JSON-RPC message, keeping
/// the retry classification the reference's `an` needs.
pub(crate) struct RequestFailure {
    pub(crate) kind: ListFailureKind,
    pub(crate) message: String,
    /// The raw body of a streamable-HTTP non-2xx POST, kept for the legacy
    /// HTTP+SSE rescue's JSON-RPC check (the reference's `Ow.data.text`).
    pub(crate) http_body: Option<String>,
}

impl RequestFailure {
    pub(crate) fn transport(message: impl Into<String>) -> Self {
        Self { kind: ListFailureKind::Transport, message: message.into(), http_body: None }
    }

    pub(crate) fn timeout(message: impl Into<String>) -> Self {
        Self { kind: ListFailureKind::Timeout, message: message.into(), http_body: None }
    }

    pub(crate) fn http(status: u16, message: impl Into<String>) -> Self {
        Self { kind: ListFailureKind::Http(status), message: message.into(), http_body: None }
    }

    pub(crate) fn http_with_body(status: u16, body: String, message: impl Into<String>) -> Self {
        Self { kind: ListFailureKind::Http(status), message: message.into(), http_body: Some(body) }
    }

    pub(crate) fn message(self) -> String {
        self.message
    }
}

/// A failure from the request read path (`read_response`,
/// `read_response_frames`): the timeout sentence is terminal, every other
/// error is a transport failure.
pub(crate) fn response_request_failure(message: String) -> RequestFailure {
    let kind = classify_transport_error(&message);
    RequestFailure { kind, message, http_body: None }
}

impl ResourceListSource for WsClient {
    async fn resource_list_page(
        &mut self,
        cursor: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, ListFailureKind> {
        let params = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
        self.request_within("resources/list", params, deadline)
            .await
            .map_err(|error| ws_list_failure(&error))
    }
}

impl ResourceListSource for RemoteClient {
    async fn resource_list_page(
        &mut self,
        cursor: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, ListFailureKind> {
        let params = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
        self.request_classified("resources/list", params, deadline)
            .await
            .map_err(|failure| failure.kind)
    }

    fn modern_era(&self) -> bool {
        self.modern()
    }
}

impl ResourceListSource for StdioClient {
    async fn resource_list_page(
        &mut self,
        cursor: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, ListFailureKind> {
        let id = self.next_id;
        self.next_id += 1;
        let params = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
        let protocol = self.protocol.get();
        let params = match protocol.as_deref() {
            Some(version) => enveloped_params(version, params),
            None => params,
        };
        let mut message = json!({"method": "resources/list", "jsonrpc": "2.0", "id": id});
        if !params.as_object().is_none_or(serde_json::Map::is_empty) {
            message["params"] = params;
        }
        self.write_line(&json_text(&message), deadline)
            .await
            .map_err(|error| classify_transport_error(&error))?;
        self.read_response(id, deadline).await.map_err(|error| classify_transport_error(&error))
    }

    fn modern_era(&self) -> bool {
        self.modern()
    }
}

impl ResourceListSource for Client {
    async fn resource_list_page(
        &mut self,
        cursor: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, ListFailureKind> {
        match self {
            Client::Stdio(client) => client.resource_list_page(cursor, deadline).await,
            Client::Remote(client) => client.resource_list_page(cursor, deadline).await,
            Client::Ws(client) => client.resource_list_page(cursor, deadline).await,
        }
    }

    fn modern_era(&self) -> bool {
        match self {
            Client::Stdio(client) => ResourceListSource::modern_era(client),
            Client::Remote(client) => ResourceListSource::modern_era(client),
            Client::Ws(client) => ResourceListSource::modern_era(client),
        }
    }
}

/// How one client answers one page of a paginated list (`tools/list`,
/// `prompts/list`, `resources/list`), feeding both shared walks over every
/// transport: the legacy `gn` walk (`list_walk_checked` /
/// `list_all_walk`) and the modern `tools/list` `_listAllPages` walk
/// (`list_modern_tools_checked`). A failed page keeps its classification
/// and, when it has one, its error sentence.
pub(crate) trait ListSource {
    async fn list_page(
        &mut self,
        method: &str,
        cursor: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, ListPageFailure>;

    /// Whether the connection negotiated the 2026-07-28 era.
    fn modern_era(&self) -> bool {
        false
    }

    /// Records a successful walk of `tools/list` for a source that keeps the
    /// listing for call-time output-schema validation.
    fn note_tools_listed(&mut self, _tools: &[Value]) {}

    /// Whether a `tools/list` result drops tools whose `inputSchema` carries
    /// an invalid `x-mcp-header` declaration: the reference's
    /// `_excludeInvalidXMcpHeaderTools` runs only on the modern era and only
    /// for non-stdio transports.
    fn filters_invalid_x_mcp_header_tools(&self) -> bool {
        false
    }
}

impl ListSource for WsClient {
    async fn list_page(
        &mut self,
        method: &str,
        cursor: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, ListPageFailure> {
        let params = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
        self.request_within(method, params, deadline).await.map_err(|error| ListPageFailure {
            kind: ws_list_failure(&error),
            message: Some(error),
        })
    }
}

impl ListSource for RemoteClient {
    async fn list_page(
        &mut self,
        method: &str,
        cursor: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, ListPageFailure> {
        let params = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
        self.request_classified(method, params, deadline).await.map_err(|failure| ListPageFailure {
            kind: failure.kind,
            message: Some(failure.message),
        })
    }

    fn modern_era(&self) -> bool {
        self.modern()
    }

    fn note_tools_listed(&mut self, tools: &[Value]) {
        if self.modern() {
            self.tools_listing = tools.to_vec();
        }
    }

    fn filters_invalid_x_mcp_header_tools(&self) -> bool {
        self.modern()
    }
}

impl ListSource for StdioClient {
    async fn list_page(
        &mut self,
        method: &str,
        cursor: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, ListPageFailure> {
        let id = self.next_id;
        self.next_id += 1;
        let params = cursor.map_or_else(|| json!({}), |cursor| json!({"cursor": cursor}));
        let protocol = self.protocol.get();
        let params = match protocol.as_deref() {
            Some(version) => enveloped_params(version, params),
            None => params,
        };
        let mut message = json!({"method": method, "jsonrpc": "2.0", "id": id});
        if !params.as_object().is_none_or(serde_json::Map::is_empty) {
            message["params"] = params;
        }
        self.write_line(&json_text(&message), deadline).await.map_err(|error| ListPageFailure {
            kind: classify_transport_error(&error),
            message: Some(error),
        })?;
        self.read_response(id, deadline).await.map_err(|error| ListPageFailure {
            kind: classify_transport_error(&error),
            message: Some(error),
        })
    }

    fn modern_era(&self) -> bool {
        self.modern()
    }

    fn note_tools_listed(&mut self, tools: &[Value]) {
        if self.modern() {
            self.tools_listing = tools.to_vec();
        }
    }
}

impl ListSource for Client {
    async fn list_page(
        &mut self,
        method: &str,
        cursor: Option<&str>,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<Value, ListPageFailure> {
        match self {
            Client::Stdio(client) => client.list_page(method, cursor, deadline).await,
            Client::Remote(client) => client.list_page(method, cursor, deadline).await,
            Client::Ws(client) => client.list_page(method, cursor, deadline).await,
        }
    }

    fn modern_era(&self) -> bool {
        match self {
            Client::Stdio(client) => ListSource::modern_era(client),
            Client::Remote(client) => ListSource::modern_era(client),
            Client::Ws(client) => ListSource::modern_era(client),
        }
    }

    fn note_tools_listed(&mut self, tools: &[Value]) {
        match self {
            Client::Stdio(client) => client.note_tools_listed(tools),
            Client::Remote(client) => client.note_tools_listed(tools),
            Client::Ws(_) => {}
        }
    }

    fn filters_invalid_x_mcp_header_tools(&self) -> bool {
        match self {
            Client::Remote(client) => ListSource::filters_invalid_x_mcp_header_tools(client),
            Client::Stdio(_) | Client::Ws(_) => false,
        }
    }
}

/// The reference's shared list walk (`gn`): follow `nextCursor` up to twenty
/// pages, retry a retryable failure by re-running the WHOLE walk from page 1
/// on the 250/500/1000 ms ladder (four walks), and discard the listing when
/// it keeps failing. A non-retryable failure stops after one walk.
pub(crate) async fn list_all_walk<S: ListSource>(
    source: &mut S,
    method: &str,
    deadline: Option<tokio::time::Instant>,
) -> Vec<Value> {
    let mut attempt = 0;
    loop {
        match list_walk_checked(source, method, deadline).await {
            Ok(entries) => return entries,
            Err(failure) if failure.retryable() => {
                let Some(delay) = TOOL_LIST_RETRY_DELAYS_MS.get(attempt) else {
                    return Vec::new();
                };
                tokio::time::sleep(Duration::from_millis(*delay)).await;
                attempt += 1;
            }
            Err(_) => return Vec::new(),
        }
    }
}

/// Fetches and validates one list page for both walks: a JSON-RPC error
/// answer, a missing result and an era schema failure keep the same `an`
/// classification, and the modern `tools/list` x-mcp-header filter runs
/// before the page's entries are merged. Returns the entries and the raw
/// `nextCursor`.
pub(crate) async fn fetch_list_page<S: ListSource>(
    source: &mut S,
    method: &str,
    cursor: Option<&str>,
    deadline: Option<tokio::time::Instant>,
) -> Result<(Vec<Value>, Option<String>), ListPageFailure> {
    let response = source.list_page(method, cursor, deadline).await?;
    let Some(result) = response.get("result") else {
        let code =
            response.get("error").and_then(|error| error.get("code")).and_then(Value::as_i64);
        let message = response
            .get("error")
            .and_then(|error| error.get("message"))
            .and_then(Value::as_str)
            .map(str::to_owned);
        return Err(ListPageFailure { kind: ListFailureKind::JsonRpc(code), message });
    };
    // A page that fails the result schema is the reference's retryable
    // `InvalidResult`: the caller retries the whole walk from page 1 and
    // drops the listing when it keeps failing.
    let mut page = list_page_entries(method, result, source.modern_era()).map_err(|message| {
        ListPageFailure { kind: ListFailureKind::Schema, message: Some(message) }
    })?;
    if method == "tools/list" && source.filters_invalid_x_mcp_header_tools() {
        page = exclude_invalid_x_mcp_header_tools(page);
    }
    let next = result.get("nextCursor").and_then(Value::as_str).map(str::to_owned);
    Ok((page, next))
}

/// The reference's shared legacy list walk (`gn`): follow `nextCursor` up to
/// twenty pages, stop on an empty cursor or the entry bound, and return the
/// page failure for the caller's retry classification. The modern era keeps
/// it for `prompts/list` and `resources/list`, and it serves the legacy era's
/// `tools/list` as well (modern `tools/list` in `list_modern` and
/// `list_all_tools` rides `list_modern_tools_checked`).
pub(crate) async fn list_walk_checked<S: ListSource>(
    source: &mut S,
    method: &str,
    deadline: Option<tokio::time::Instant>,
) -> Result<Vec<Value>, ListPageFailure> {
    let mut entries = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0_usize;
    loop {
        pages += 1;
        // The entry bound is checked after every page, so only the page bound
        // can fire here.
        if pages > MAX_MCP_PAGES {
            break;
        }
        let (page, next) = fetch_list_page(source, method, cursor.as_deref(), deadline).await?;
        entries.extend(page);
        // The entry bound ends the list even on a page that carries no
        // cursor: the reference's shared `gn` checks it after each page.
        if entries.len() > MAX_MCP_ENTRIES {
            break;
        }
        cursor = next.filter(|next| !next.is_empty());
        if cursor.is_none() {
            break;
        }
    }
    if method == "tools/list" {
        source.note_tools_listed(&entries);
    }
    Ok(entries)
}

/// The reference SDK's `_listAllPages` walk for `tools/list`
/// (chunk-x6331nnc.js): page 1 carries no cursor, then follow each raw
/// `nextCursor` while it is defined and not already visited. A repeated
/// cursor ends the walk silently; once 64 pages have been fetched and an
/// unvisited cursor remains, the walk throws `ListPaginationExceeded` and
/// discards the whole listing. No retry lives here: the callers own the retry
/// ladder and the error classification.
pub(crate) async fn list_modern_tools_checked<S: ListSource>(
    source: &mut S,
    deadline: Option<tokio::time::Instant>,
) -> Result<Vec<Value>, ListPageFailure> {
    let (mut entries, mut next) = fetch_list_page(source, "tools/list", None, deadline).await?;
    let mut visited: HashSet<String> = HashSet::new();
    let mut pages = 1_usize;
    while let Some(cursor) = next {
        if visited.contains(&cursor) {
            break;
        }
        if pages >= MODERN_LIST_MAX_PAGES {
            return Err(ListPageFailure {
                kind: ListFailureKind::PaginationExceeded,
                message: Some(format!(
                    "tools/list: exceeded listMaxPages ({MODERN_LIST_MAX_PAGES}); server pagination did not terminate"
                )),
            });
        }
        visited.insert(cursor.clone());
        let (page, after) = fetch_list_page(source, "tools/list", Some(&cursor), deadline).await?;
        entries.extend(page);
        pages += 1;
        next = after;
    }
    source.note_tools_listed(&entries);
    Ok(entries)
}

/// The list result's array key for a list method.
pub(crate) fn list_key(method: &str) -> &'static str {
    match method {
        "tools/list" => "tools",
        "prompts/list" => "prompts",
        _ => "resources",
    }
}

/// One list page validated against the era's result schema: the envelope
/// (a result object, an optional object `_meta`, the method's entry array and
/// an optional string `nextCursor`) and each entry. A malformed page fails the
/// whole listing (`InvalidResult`, retried by the walk).
pub(crate) fn list_page_entries(
    method: &str,
    result: &Value,
    modern: bool,
) -> Result<Vec<Value>, String> {
    if modern {
        if let Some(reason) = modern_list_result_failure(method, result) {
            return Err(reason);
        }
        let key = list_key(method);
        let list = result
            .get(key)
            .and_then(Value::as_array)
            .ok_or_else(|| format!("Invalid result for {method}: {key}: Invalid input"))?;
        return Ok(list.clone());
    }
    let Some(object) = result.as_object() else {
        return Err(format!("Invalid result for {method}: Invalid input"));
    };
    if !object.get("_meta").is_none_or(Value::is_object) {
        return Err(format!("Invalid result for {method}: _meta: Invalid input"));
    }
    let key = list_key(method);
    let Some(list) = object.get(key).and_then(Value::as_array) else {
        return Err(format!("Invalid result for {method}: {key}: Invalid input"));
    };
    let entries = if key == "tools" {
        parse_tools_page(list).map_err(|reason| format!("Invalid result for {method}: {reason}"))?
    } else if key == "resources" {
        if let Some(reason) = resource_list_result_failure(result) {
            return Err(reason);
        }
        list.clone()
    } else {
        if let Some((index, _)) =
            list.iter().enumerate().find(|(_, entry)| !prompt_entry_valid(entry))
        {
            return Err(format!("Invalid result for {method}: prompts.{index}: Invalid input"));
        }
        list.clone()
    };
    if !object.get("nextCursor").is_none_or(Value::is_string) {
        return Err(format!("Invalid result for {method}: nextCursor: Invalid input"));
    }
    Ok(entries)
}

/// The reference's `er` retry delays for a paginated list (`gn`).
pub(crate) const RESOURCE_LIST_RETRY_DELAYS_MS: [u64; 3] = [250, 500, 1000];

/// One `resources/list` attempt's failure and whether the reference's `an`
/// retries it.
pub(crate) struct ResourceListFailure {
    pub(crate) kind: ListFailureKind,
}

/// The reference's `fetchResourcesForClient` listing loop (`gn`): follow
/// `nextCursor` up to twenty pages, retry a retryable failure on the
/// 250/500/1000 ms ladder, and return `None` on any failure so the caller
/// keeps no memo.
pub(crate) async fn fetch_resource_rows<S: ResourceListSource>(
    source: &mut S,
    deadline: Option<tokio::time::Instant>,
) -> Option<Vec<Value>> {
    let mut attempt = 0;
    loop {
        match fetch_resource_rows_attempt(source, deadline).await {
            Ok(rows) => return Some(rows),
            Err(failure) if failure.kind.retryable() => {
                let delay = RESOURCE_LIST_RETRY_DELAYS_MS.get(attempt)?;
                tokio::time::sleep(Duration::from_millis(*delay)).await;
                attempt += 1;
            }
            Err(_) => return None,
        }
    }
}

pub(crate) async fn fetch_resource_rows_attempt<S: ResourceListSource>(
    source: &mut S,
    deadline: Option<tokio::time::Instant>,
) -> Result<Vec<Value>, ResourceListFailure> {
    let mut rows = Vec::new();
    let mut cursor: Option<String> = None;
    let mut pages = 0_usize;
    loop {
        pages += 1;
        let response = source
            .resource_list_page(cursor.as_deref(), deadline)
            .await
            .map_err(|kind| ResourceListFailure { kind })?;
        if let Some(error) = response.get("error") {
            return Err(ResourceListFailure {
                kind: ListFailureKind::JsonRpc(error.get("code").and_then(Value::as_i64)),
            });
        }
        let Some(result) = response.get("result") else {
            return Err(ResourceListFailure { kind: ListFailureKind::Transport });
        };
        if source.modern_era() && modern_list_result_failure("resources/list", result).is_some() {
            return Err(ResourceListFailure { kind: ListFailureKind::Schema });
        }
        if resource_list_result_failure(result).is_some() {
            return Err(ResourceListFailure { kind: ListFailureKind::Schema });
        }
        let Some(list) = result.get("resources").and_then(Value::as_array) else {
            return Err(ResourceListFailure { kind: ListFailureKind::Schema });
        };
        rows.extend(list.iter().cloned());
        match result.get("nextCursor").and_then(Value::as_str) {
            Some(next) if !next.is_empty() => {
                if pages >= MAX_MCP_PAGES {
                    break;
                }
                cursor = Some(next.to_owned());
            }
            _ => break,
        }
    }
    Ok(rows)
}
