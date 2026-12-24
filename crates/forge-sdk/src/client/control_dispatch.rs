//! Inbound `control_request` dispatch: [`ControlDispatchHandle`]
//! routes permission checks, MCP JSON-RPC, and hook callbacks to the
//! appropriate handler and writes the matching `control_response` via
//! a clonable [`SharedWriter`].
//!
//! Internal: built once during [`Client::spawn`](crate::Client::spawn),
//! cloned and moved into a `tokio::spawn`'d task per inbound
//! `control_request` by the reader task in [`crate::client::runtime`].
//! The clonable writer + the `tokio::spawn` mean a slow callback cannot
//! block the read loop, and cancellation of the actor's `select!` cannot
//! drop a `control_response` write mid-flight.
//!
//! Used the same way during the synchronous init handshake - the
//! init loop calls [`ControlDispatchHandle::dispatch`] directly for
//! interleaved `control_request`s, since no concurrent reader exists
//! yet.

use std::collections::HashMap;
use std::sync::Arc;

use crate::Error;
use crate::control::{
    AllowBehavior, ControlRequest, ControlRequestKind, ControlResponse, ControlResponseKind,
    ControlResponseType,
};
use crate::hooks::callback::ErasedHookCallback;
use crate::hooks::{HookContext, HookDecision, HookKind};
use crate::mcp::orchestration::{Dispatched, McpHosts};
use crate::mcp::protocol::JsonRpcRequest;
use crate::permissions::CanUseToolCallback;
use crate::transport::process::SharedWriter;
use forge_primitives::hooks::outputs::encode_updated_input_wrapper;
use forge_primitives::{PermissionDecision, ToolPermissionContext};

// =============================================================================
// Detached dispatch - inbound `control_request`s go through
// `dispatch`, which writes the matching `control_response` via a
// clonable [`SharedWriter`]. The reader task in
// [`crate::client::runtime`] `tokio::spawn`s a fresh task per
// inbound request so a slow callback can't block the read loop AND
// cancellation of the actor's `select!` over a command channel +
// `next_event` cannot drop the response write mid-flight.
// =============================================================================

/// Clonable bundle of state + writer that dispatches a single
/// `control_request`. Internal - built once during
/// [`Client::spawn`](crate::Client::spawn) and cloned by the reader
/// task per inbound request.
///
/// Each field is `Arc`-backed (or `Clone`); cloning the handle is
/// cheap. Designed to be moved into a `tokio::spawn`'d task per
/// inbound `control_request`.
#[derive(Clone)]
pub(crate) struct ControlDispatchHandle {
    writer: Arc<SharedWriter>,
    can_use_tool: Option<Arc<dyn CanUseToolCallback>>,
    auto_approve_tool: Option<crate::options::AutoApproveToolPredicate>,
    mcp_hosts: McpHosts,
    hook_callbacks: HashMap<String, Arc<dyn ErasedHookCallback>>,
    session_id: crate::client::runtime::SharedSessionId,
}

impl std::fmt::Debug for ControlDispatchHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlDispatchHandle")
            .field("writer", &self.writer)
            .field("can_use_tool", &self.can_use_tool.as_ref().map(|_| "<callback>"))
            .field("auto_approve_tool", &self.auto_approve_tool.as_ref().map(|_| "<predicate>"))
            .field("mcp_hosts", &self.mcp_hosts)
            .field("hook_callbacks", &format!("<{} hooks>", self.hook_callbacks.len()))
            .field("session_id", &"<shared>")
            .finish()
    }
}

/// The subtype a request crossed as, for a failure record that has to say
/// which kind of control request went unanswered.
///
/// **An unknown subtype keeps its own string**: that is the one case the
/// record is most useful for, and folding it to a literal "unknown" would
/// discard the only name the CLI gave it.
fn control_subtype(kind: &ControlRequestKind) -> std::borrow::Cow<'_, str> {
    match kind {
        ControlRequestKind::CanUseTool { .. } => std::borrow::Cow::Borrowed("can_use_tool"),
        ControlRequestKind::McpMessage { .. } => std::borrow::Cow::Borrowed("mcp_message"),
        ControlRequestKind::HookCallback { .. } => std::borrow::Cow::Borrowed("hook_callback"),
        ControlRequestKind::Unknown { subtype, .. } => std::borrow::Cow::Borrowed(subtype.as_str()),
    }
}

impl ControlDispatchHandle {
    pub(crate) fn new(
        writer: Arc<SharedWriter>,
        can_use_tool: Option<Arc<dyn CanUseToolCallback>>,
        auto_approve_tool: Option<crate::options::AutoApproveToolPredicate>,
        mcp_hosts: McpHosts,
        hook_callbacks: HashMap<String, Arc<dyn ErasedHookCallback>>,
        session_id: crate::client::runtime::SharedSessionId,
    ) -> Self {
        Self { writer, can_use_tool, auto_approve_tool, mcp_hosts, hook_callbacks, session_id }
    }

    /// Capture a session id from an incoming Message. No-op once a
    /// non-empty id has been bound. Called by the reader task on every
    /// message.
    pub(crate) fn capture_session_id_from(&self, msg: &forge_primitives::Message) {
        if let Some(id) = msg.session_id()
            && !id.is_empty()
        {
            let mut current = self.session_id.write();
            if current.is_empty() {
                *current = id.to_string();
                tracing::debug!(session_id = %*current, "client session_id bound");
            }
        }
    }

    /// Dispatch one inbound `control_request`. Routes the request
    /// to the right handler (MCP, hook callback, `can_use_tool`) and
    /// writes the matching `control_response` via the cloned
    /// [`SharedWriter`]. Safe to call from a `tokio::spawn`'d task -
    /// runs to completion regardless of caller cancellation.
    ///
    /// On handler failure the CLI is best-effort answered with an
    /// error `control_response` before the error surfaces - an
    /// unanswered request hangs the subprocess's in-flight tool call.
    ///
    /// # Errors
    ///
    /// Same shape as `Client::handle_control`: encode/serialise
    /// failures from [`Error::message_parse`] / [`Error::encode`],
    /// and write failures from the underlying writer.
    pub(crate) async fn dispatch(&self, req: ControlRequest) -> Result<(), Error> {
        let request_id = req.request_id.clone();
        // Owned before the request moves into the handler: an unknown
        // subtype's own string is the record's only name for it.
        let subtype = control_subtype(&req.request).into_owned();
        let result = self.dispatch_inner(req).await;
        if let Err(err) = &result {
            // **The record this failure gets, and the only one that can name
            // the session.** A stalled stdin surfaces here as a hung turn,
            // and the error response written next is the CLI's only answer -
            // unless that write fails too, which its own record carries.
            tracing::warn!(
                target: crate::logging::targets::BRIDGE_LIFECYCLE,
                event_name = "control_dispatch_failed",
                session_id = %self.session_id.read(),
                request_id = %request_id.as_deref().unwrap_or(""),
                subtype = %subtype,
                error = %err,
                "a control request failed; the error response is the CLI's only answer",
            );
            self.write_error_response(request_id.as_deref(), &err.to_string()).await;
        }
        result
    }

    /// Best-effort error `control_response` for a request we could not
    /// handle. The CLI blocks on an unanswered request, so any frame
    /// carrying a `request_id` must be answered even on failure.
    pub(crate) async fn write_error_response(&self, request_id: Option<&str>, error: &str) {
        let resp = ControlResponse {
            ty: ControlResponseType::ControlResponse,
            response: ControlResponseKind::Error {
                request_id: request_id.map(str::to_string),
                error: error.to_string(),
            },
        };
        match serde_json::to_string(&resp) {
            Ok(mut line) => {
                line.push('\n');
                if let Err(write_err) = self.writer.write_line(&line).await {
                    // **The CLI stays blocked on this request**, so the
                    // record names the session and the request it is blocked
                    // on: without them a hung turn has no owner.
                    tracing::warn!(
                        target: crate::logging::targets::BRIDGE_LIFECYCLE,
                        event_name = "control_error_response_failed",
                        session_id = %self.session_id.read(),
                        request_id = %request_id.unwrap_or(""),
                        error = %write_err,
                        "the error control_response could not be written; the CLI is waiting on it",
                    );
                }
            }
            Err(e) => {
                tracing::debug!(error = %e, "error control_response encode failed");
            }
        }
    }

    async fn dispatch_inner(&self, req: ControlRequest) -> Result<(), Error> {
        let original_input = req.original_tool_input().cloned();

        if let ControlRequestKind::Unknown { subtype, raw } = &req.request {
            tracing::warn!(
                %subtype,
                raw = %raw,
                request_id = %req.request_id.as_deref().unwrap_or(""),
                "unknown control_request subtype - responding with error, session continues"
            );
            return self.write_unsupported(&req).await;
        }

        if let ControlRequestKind::McpMessage { server_name, message } = &req.request {
            return self.handle_mcp(&req, server_name, message).await;
        }

        if let ControlRequestKind::HookCallback { callback_id, input, tool_use_id } = &req.request {
            return self.handle_hook(&req, callback_id, input, tool_use_id.as_deref()).await;
        }

        let decision = match (&self.can_use_tool, &req.request) {
            (
                Some(cb),
                ControlRequestKind::CanUseTool {
                    tool_name,
                    input,
                    tool_use_id,
                    agent_id,
                    permission_suggestions,
                    blocked_path,
                    decision_reason,
                    title,
                    display_name,
                    description,
                    ..
                },
            ) => {
                // Auto-approve fast-path. When the caller configured
                // an `auto_approve_tool` predicate on Options
                // (typically: "any tool whose name starts with
                // mcp__<server>__ for one of my in-process MCP
                // servers"), tools that match skip the permission
                // prompt. The predicate's call sites stay in the
                // configurator (forge-agent / forge-workspace) so
                // forge-sdk doesn't hardcode server names.
                if self.auto_approve_tool.as_ref().is_some_and(|p| p(tool_name)) {
                    tracing::trace!(
                        target: "forge_sdk::control_dispatch",
                        tool_name = %tool_name,
                        "auto-approving via Options::auto_approve_tool predicate"
                    );
                    PermissionDecision::allow()
                } else {
                    let suggestions: Vec<forge_primitives::PermissionUpdate> =
                        permission_suggestions
                            .iter()
                            .filter_map(|v| match serde_json::from_value(v.clone()) {
                                Ok(s) => Some(s),
                                Err(e) => {
                                    tracing::warn!(
                                        error = %e,
                                        raw = %v,
                                        "permission_suggestion failed to decode; dropping (CLI schema drift?)"
                                    );
                                    None
                                }
                            })
                            .collect();
                    let ctx = ToolPermissionContext::new(
                        tool_name.clone(),
                        input.clone(),
                        tool_use_id.clone(),
                        agent_id.clone(),
                    )
                    .with_suggestions(suggestions)
                    .with_display(
                        blocked_path.clone(),
                        decision_reason.clone(),
                        title.clone(),
                        display_name.clone(),
                        description.clone(),
                    );
                    cb.call(ctx).await
                }
            }
            (None, ControlRequestKind::CanUseTool { .. }) => {
                PermissionDecision::deny("no permission callback registered")
            }
            _ => {
                return self.write_unsupported(&req).await;
            }
        };

        let behavior = if decision.is_allow() {
            let perms = decision.updated_permissions();
            let updated_permissions = if perms.is_empty() {
                None
            } else {
                Some(
                    serde_json::to_value(perms)
                        .map_err(|e| Error::encode("updated_permissions", e))?,
                )
            };
            AllowBehavior::Allow {
                updated_input: decision
                    .updated_input()
                    .cloned()
                    .or(original_input)
                    .unwrap_or(serde_json::Value::Null),
                updated_permissions,
            }
        } else {
            AllowBehavior::Deny {
                message: decision.reason().unwrap_or("denied").to_string(),
                interrupt: false,
            }
        };

        let resp = req
            .build_response(behavior)
            .map_err(|e| Error::message_parse(format!("could not build control response: {e}")))?;
        let mut line = serde_json::to_string(&resp).map_err(|e| {
            Error::message_parse(format!("could not serialise control response: {e}"))
        })?;
        line.push('\n');
        self.writer.write_line(&line).await
    }

    async fn write_unsupported(&self, req: &ControlRequest) -> Result<(), Error> {
        let resp = ControlResponse {
            ty: ControlResponseType::ControlResponse,
            response: ControlResponseKind::Error {
                request_id: req.request_id.clone(),
                error: "unsupported control-request subtype".into(),
            },
        };
        let mut line = serde_json::to_string(&resp)
            .map_err(|e| Error::message_parse(format!("error response serialise: {e}")))?;
        line.push('\n');
        self.writer.write_line(&line).await
    }

    async fn handle_mcp(
        &self,
        req: &ControlRequest,
        server_name: &str,
        message: &serde_json::Value,
    ) -> Result<(), Error> {
        let jsonrpc: JsonRpcRequest = serde_json::from_value(message.clone())
            .map_err(|e| Error::message_parse(format!("bad JSON-RPC envelope: {e}")))?;

        let jsonrpc_response = match self.mcp_hosts.dispatch(server_name, &jsonrpc).await {
            Dispatched::Response(r) => serde_json::to_value(&r)
                .map_err(|e| Error::message_parse(format!("mcp response serialise: {e}")))?,
            Dispatched::Notification => serde_json::json!({"jsonrpc": "2.0", "result": {}}),
            Dispatched::UnknownServer => {
                let resp = ControlResponse {
                    ty: ControlResponseType::ControlResponse,
                    response: ControlResponseKind::Error {
                        request_id: req.request_id.clone(),
                        error: format!("unknown MCP server: {server_name}"),
                    },
                };
                let mut line = serde_json::to_string(&resp)
                    .map_err(|e| Error::message_parse(format!("error response serialise: {e}")))?;
                line.push('\n');
                return self.writer.write_line(&line).await;
            }
        };

        let wrapper = serde_json::json!({"mcp_response": jsonrpc_response});
        let resp = ControlResponse {
            ty: ControlResponseType::ControlResponse,
            response: ControlResponseKind::Success {
                request_id: req.request_id.clone(),
                response: Some(wrapper),
            },
        };
        let mut line = serde_json::to_string(&resp)
            .map_err(|e| Error::message_parse(format!("mcp control response serialise: {e}")))?;
        line.push('\n');
        self.writer.write_line(&line).await
    }

    async fn handle_hook(
        &self,
        req: &ControlRequest,
        callback_id: &str,
        input: &serde_json::Value,
        tool_use_id: Option<&str>,
    ) -> Result<(), Error> {
        let received_at = std::time::Instant::now();
        let event_name = input
            .get("hook_event_name")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("Unknown")
            .to_string();
        let kind = HookKind::from_wire(&event_name);
        let session_id = self.session_id.read().clone();

        // The three traces below bracket the hook dispatch so a
        // CLI-side hook timeout (control_cancel_request) can always be
        // attributed: either forge answered late or the CLI never read
        // the response.
        tracing::debug!(
            target: crate::logging::targets::BRIDGE_LIFECYCLE,
            session_id = %session_id,
            hook = %event_name,
            %callback_id,
            request_id = %req.request_id.as_deref().unwrap_or(""),
            "hook dispatch-received",
        );

        let ctx = HookContext {
            kind,
            tool_name: input
                .get("tool_name")
                .and_then(serde_json::Value::as_str)
                .map(str::to_string),
            session_id,
            tool_use_id: tool_use_id.map(str::to_string),
        };

        let decision = if let Some(cb) = self.hook_callbacks.get(callback_id) {
            let decision = cb.call_erased(input.clone(), ctx).await;
            tracing::debug!(
                target: crate::logging::targets::BRIDGE_LIFECYCLE,
                session_id = %self.session_id.read(),
                hook = %event_name,
                %callback_id,
                elapsed_ms = u64::try_from(received_at.elapsed().as_millis()).unwrap_or(u64::MAX),
                "hook callback-done",
            );
            decision
        } else {
            tracing::warn!(%callback_id, "hook_callback for unknown id; passthrough");
            HookDecision::passthrough()
        };

        let ctrl = if decision.is_deferred() {
            let mut defer_body = serde_json::Map::new();
            defer_body.insert("async".into(), serde_json::Value::Bool(true));
            if let Some(timeout) = decision.defer_timeout_ms() {
                defer_body.insert("asyncTimeout".into(), serde_json::json!(timeout));
            }
            ControlResponse {
                ty: ControlResponseType::ControlResponse,
                response: ControlResponseKind::Success {
                    request_id: req.request_id.clone(),
                    response: Some(serde_json::Value::Object(defer_body)),
                },
            }
        } else {
            let mut response_body = match (decision.is_allow(), decision.reason()) {
                (true, _) => serde_json::json!({}),
                (false, Some(reason)) => serde_json::json!({"decision": "block", "reason": reason}),
                (false, None) => serde_json::json!({"decision": "block"}),
            };

            if let Some(updated) = decision.updated_input()
                && let Some(wrapper) = encode_updated_input_wrapper(kind, updated)
                && let Some(map) = response_body.as_object_mut()
            {
                map.insert("hookSpecificOutput".into(), wrapper);
            }

            ControlResponse {
                ty: ControlResponseType::ControlResponse,
                response: ControlResponseKind::Success {
                    request_id: req.request_id.clone(),
                    response: Some(response_body),
                },
            }
        };

        let encode_label =
            if decision.is_deferred() { "deferred hook payload" } else { "hook response" };
        let mut line = serde_json::to_string(&ctrl).map_err(|e| Error::encode(encode_label, e))?;
        line.push('\n');
        self.writer.write_line(&line).await?;
        tracing::debug!(
            target: crate::logging::targets::BRIDGE_LIFECYCLE,
            session_id = %self.session_id.read(),
            hook = %event_name,
            %callback_id,
            elapsed_ms = u64::try_from(received_at.elapsed().as_millis()).unwrap_or(u64::MAX),
            "hook response-written",
        );
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::control::ControlRequestType;
    use crate::mcp::McpServerBuilder;

    /// A handler failure (here: unparseable JSON-RPC envelope for a
    /// registered MCP server) must still answer the CLI with an error
    /// control_response - an unanswered request_id hangs the
    /// subprocess's in-flight tool call forever.
    #[tokio::test]
    async fn dispatch_answers_with_error_response_on_handler_failure() {
        let (writer, mut lines) = SharedWriter::test_stub();
        let hosts = McpHosts::new(
            vec![("forge".to_owned(), McpServerBuilder::new("forge", "1.0").build())],
            HashMap::new(),
        );
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            hosts,
            HashMap::new(),
            Arc::new(parking_lot::RwLock::new(String::new())),
        );

        let req = ControlRequest {
            ty: ControlRequestType::ControlRequest,
            request_id: Some("req-err-1".to_owned()),
            request: ControlRequestKind::McpMessage {
                server_name: "forge".to_owned(),
                message: serde_json::Value::String("not a jsonrpc envelope".to_owned()),
            },
        };

        let result = handle.dispatch(req).await;
        assert!(result.is_err(), "parse failure still surfaces to the caller");

        let line = lines.recv().await.expect("an error control_response was written");
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(v["type"], "control_response");
        assert_eq!(v["response"]["subtype"], "error");
        assert_eq!(v["response"]["request_id"], "req-err-1");
    }

    /// An unroutable message must not take the notification path, which
    /// answers an id-less empty result - that would report success for a
    /// request no server ever saw.
    #[tokio::test]
    async fn unknown_server_answers_error_not_empty_success() {
        let (writer, mut lines) = SharedWriter::test_stub();
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            Arc::new(parking_lot::RwLock::new(String::new())),
        );

        let req = ControlRequest {
            ty: ControlRequestType::ControlRequest,
            request_id: Some("req-unknown-1".to_owned()),
            request: ControlRequestKind::McpMessage {
                server_name: "nope".to_owned(),
                message: serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}),
            },
        };
        handle.dispatch(req).await.expect("unknown server is answered, not an Err");

        let line = lines.recv().await.expect("a control_response was written");
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(v["response"]["subtype"], "error");
        assert_eq!(v["response"]["request_id"], "req-unknown-1");
        assert!(v["response"]["response"]["mcp_response"].is_null(), "must not be a success body");
    }

    /// A control_request whose subtype forge does not know must answer
    /// the CLI with an error response (so the CLI's awaiting tool call
    /// unblocks) and must not error the dispatch itself - the session
    /// continues.
    #[tokio::test]
    async fn unknown_subtype_answers_error_and_continues() {
        let (writer, mut lines) = SharedWriter::test_stub();
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            McpHosts::new(Vec::new(), HashMap::new()),
            HashMap::new(),
            Arc::new(parking_lot::RwLock::new(String::new())),
        );

        let req = ControlRequest {
            ty: ControlRequestType::ControlRequest,
            request_id: Some("req-unknown-subtype-1".to_owned()),
            request: ControlRequestKind::Unknown {
                subtype: "hologram_project".to_owned(),
                raw: serde_json::json!({"subtype": "hologram_project"}),
            },
        };
        handle.dispatch(req).await.expect("unknown subtype is answered, dispatch continues");

        let line = lines.recv().await.expect("an error control_response was written");
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(v["type"], "control_response");
        assert_eq!(v["response"]["subtype"], "error");
        assert_eq!(v["response"]["request_id"], "req-unknown-subtype-1");
        assert!(
            v["response"]["error"].as_str().is_some_and(|e| e.contains("unsupported")),
            "the error names the unsupported subtype: {v}"
        );
    }
}
