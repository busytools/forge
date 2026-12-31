//! Inbound `control_request` dispatch: [`ControlDispatchHandle`]
//! routes permission checks, host tool calls, and hook callbacks to the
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
//! Used the same way during the init handshake: the init loop spawns a
//! detached task per interleaved `control_request`, sharing the reader
//! task's in-flight map, since no concurrent reader exists yet.

use std::collections::HashMap;
use std::sync::Arc;

use futures_util::FutureExt;

use crate::Error;
use crate::control::{
    AllowBehavior, ControlRequest, ControlRequestKind, ControlResponse, ControlResponseKind,
    ControlResponseType,
};
use crate::hooks::callback::ErasedHookCallback;
use crate::hooks::{HookContext, HookDecision, HookKind};
use crate::host_tools::HostToolProvider;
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
    host_tools: Option<Arc<dyn HostToolProvider>>,
    hook_callbacks: HashMap<String, Arc<dyn ErasedHookCallback>>,
    session_id: crate::client::runtime::SharedSessionId,
}

impl std::fmt::Debug for ControlDispatchHandle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ControlDispatchHandle")
            .field("writer", &self.writer)
            .field("can_use_tool", &self.can_use_tool.as_ref().map(|_| "<callback>"))
            .field("auto_approve_tool", &self.auto_approve_tool.as_ref().map(|_| "<predicate>"))
            .field("host_tools", &self.host_tools.as_ref().map(|_| "<provider>"))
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
        ControlRequestKind::HostToolCall { .. } => std::borrow::Cow::Borrowed("host_tool_call"),
        ControlRequestKind::HookCallback { .. } => std::borrow::Cow::Borrowed("hook_callback"),
        ControlRequestKind::Unknown { subtype, .. } => std::borrow::Cow::Borrowed(subtype.as_str()),
    }
}

/// The message a caught panic payload carries, when it is one.
fn panic_payload_message(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_owned()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "non-string panic payload".to_owned()
    }
}

impl ControlDispatchHandle {
    pub(crate) fn new(
        writer: Arc<SharedWriter>,
        can_use_tool: Option<Arc<dyn CanUseToolCallback>>,
        auto_approve_tool: Option<crate::options::AutoApproveToolPredicate>,
        host_tools: Option<Arc<dyn HostToolProvider>>,
        hook_callbacks: HashMap<String, Arc<dyn ErasedHookCallback>>,
        session_id: crate::client::runtime::SharedSessionId,
    ) -> Self {
        Self { writer, can_use_tool, auto_approve_tool, host_tools, hook_callbacks, session_id }
    }

    /// The session id currently bound to this handle, empty until the
    /// first session-scoped frame arrives.
    pub(crate) fn session_id(&self) -> String {
        self.session_id.read().clone()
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
    /// to the right handler (host tool call, hook callback,
    /// `can_use_tool`) and writes the matching `control_response` via the cloned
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
        let result =
            match std::panic::AssertUnwindSafe(self.dispatch_inner(req)).catch_unwind().await {
                Ok(result) => result,
                Err(payload) => {
                    // A callback panic must still answer the CLI and let the
                    // detached dispatch task finish normally so the runtime
                    // removes its in-flight entry; an unwind here would strand
                    // both.
                    let message = panic_payload_message(payload.as_ref());
                    tracing::warn!(
                        target: crate::logging::targets::BRIDGE_LIFECYCLE,
                        event_name = "control_dispatch_panicked",
                        session_id = %self.session_id.read(),
                        request_id = %request_id.as_deref().unwrap_or(""),
                        subtype = %subtype,
                        panic = %crate::client::runtime::excerpt(&message, 200),
                        "a control request handler panicked; answering with an error response",
                    );
                    self.write_error_response(
                        request_id.as_deref(),
                        &format!("control request handler panicked: {message}"),
                    )
                    .await;
                    return Ok(());
                }
            };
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

        if let ControlRequestKind::HostToolCall { name, input, .. } = &req.request {
            return self.handle_host_tool_call(&req, name, input).await;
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
                // (typically: the host-native tool names it already
                // opted into), tools that match skip the permission
                // prompt. The predicate's call sites stay in the
                // configurator (forge-agent / forge-workspace) so
                // forge-sdk doesn't hardcode tool names.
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
                            .flatten()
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

    async fn handle_host_tool_call(
        &self,
        req: &ControlRequest,
        name: &str,
        input: &serde_json::Value,
    ) -> Result<(), Error> {
        let Some(provider) = self.host_tools.as_ref() else {
            self.write_error_response(req.request_id.as_deref(), "no host tools are registered")
                .await;
            return Ok(());
        };
        let reply = match std::panic::AssertUnwindSafe(provider.call(name, input.clone()))
            .catch_unwind()
            .await
        {
            Ok(reply) => reply,
            Err(payload) => {
                // A provider panic must still answer the CLI and let the
                // detached dispatch task finish normally so the runtime
                // removes its in-flight entry; an unwind here would strand
                // both.
                let message = panic_payload_message(payload.as_ref());
                tracing::warn!(
                    target: crate::logging::targets::BRIDGE_LIFECYCLE,
                    event_name = "host_tool_provider_panicked",
                    session_id = %self.session_id.read(),
                    request_id = %req.request_id.as_deref().unwrap_or(""),
                    tool = %name,
                    panic = %crate::client::runtime::excerpt(&message, 200),
                    "a host tool provider panicked while answering its call; answering with an error reply",
                );
                crate::host_tools::reply_error(format!(
                    "host tool `{name}` panicked while answering its call"
                ))
            }
        };
        let response = serde_json::to_value(&reply)
            .map_err(|e| Error::message_parse(format!("host tool reply serialise: {e}")))?;
        let resp = ControlResponse {
            ty: ControlResponseType::ControlResponse,
            response: ControlResponseKind::Success {
                request_id: req.request_id.clone(),
                response: Some(response),
            },
        };
        let mut line = serde_json::to_string(&resp).map_err(|e| {
            Error::message_parse(format!("host tool control response serialise: {e}"))
        })?;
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
    use crate::host_tools::{
        HostToolContentBlock, HostToolProvider, HostToolReply, HostToolsDeclaration,
    };

    static EMPTY_DECLARATION: HostToolsDeclaration =
        HostToolsDeclaration { instructions: None, tools: Vec::new() };

    struct FakeProvider;

    #[async_trait::async_trait]
    impl HostToolProvider for FakeProvider {
        fn declaration(&self) -> &HostToolsDeclaration {
            &EMPTY_DECLARATION
        }

        async fn call(&self, name: &str, input: serde_json::Value) -> HostToolReply {
            HostToolReply {
                content: vec![HostToolContentBlock::Text {
                    text: format!("{name} -> {}", input["x"]),
                }],
                is_error: true,
            }
        }
    }

    struct PanickingProvider;

    #[async_trait::async_trait]
    impl HostToolProvider for PanickingProvider {
        fn declaration(&self) -> &HostToolsDeclaration {
            &EMPTY_DECLARATION
        }

        async fn call(&self, _name: &str, _input: serde_json::Value) -> HostToolReply {
            panic!("provider exploded");
        }
    }

    struct PanickingHookCallback;

    #[async_trait::async_trait]
    impl ErasedHookCallback for PanickingHookCallback {
        async fn call_erased(
            &self,
            _input: serde_json::Value,
            _context: HookContext,
        ) -> HookDecision {
            panic!("hook callback exploded");
        }
    }

    fn can_use_tool_request(request_id: &str, tool_name: &str) -> ControlRequest {
        serde_json::from_value(serde_json::json!({
            "type": "control_request",
            "request_id": request_id,
            "request": {
                "subtype": "can_use_tool",
                "tool_name": tool_name,
                "input": {"probe": true},
                "tool_use_id": "tu_can_use_1"
            }
        }))
        .expect("the can_use_tool request decodes")
    }

    /// A `host_tool_call` goes to the registered provider and its reply is
    /// written back as the control_response body, `is_error` included.
    #[tokio::test]
    async fn host_tool_call_is_answered_with_the_provider_reply() {
        let (writer, mut lines) = SharedWriter::test_stub();
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            Some(Arc::new(FakeProvider)),
            HashMap::new(),
            Arc::new(parking_lot::RwLock::new(String::new())),
        );

        let req = ControlRequest {
            ty: ControlRequestType::ControlRequest,
            request_id: Some("req-host-1".to_owned()),
            request: ControlRequestKind::HostToolCall {
                name: "vault__get".to_owned(),
                input: serde_json::json!({"x": 7}),
                tool_use_id: Some("toolu_1".to_owned()),
            },
        };
        handle.dispatch(req).await.expect("the call is answered");

        let line = lines.recv().await.expect("a control_response was written");
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(v["type"], "control_response");
        assert_eq!(v["response"]["subtype"], "success");
        assert_eq!(v["response"]["request_id"], "req-host-1");
        assert_eq!(
            v["response"]["response"]["content"],
            serde_json::json!([{"type": "text", "text": "vault__get -> 7"}])
        );
        assert_eq!(v["response"]["response"]["is_error"], true);
    }

    /// A `host_tool_call` with no provider registered must answer the CLI
    /// with an error control_response naming host tools rather than
    /// hanging its awaiting tool call.
    #[tokio::test]
    async fn host_tool_call_without_a_provider_answers_an_error() {
        let (writer, mut lines) = SharedWriter::test_stub();
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            None,
            HashMap::new(),
            Arc::new(parking_lot::RwLock::new(String::new())),
        );

        let req = ControlRequest {
            ty: ControlRequestType::ControlRequest,
            request_id: Some("req-host-2".to_owned()),
            request: ControlRequestKind::HostToolCall {
                name: "vault__get".to_owned(),
                input: serde_json::json!({}),
                tool_use_id: None,
            },
        };
        handle.dispatch(req).await.expect("the call is answered, not an Err");

        let line = lines.recv().await.expect("an error control_response was written");
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(v["type"], "control_response");
        assert_eq!(v["response"]["subtype"], "error");
        assert_eq!(v["response"]["request_id"], "req-host-2");
        assert!(
            v["response"]["error"].as_str().is_some_and(|e| e.contains("host tools")),
            "the error names host tools: {v}"
        );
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
            None,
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

    /// A provider panic must still answer the CLI with an is_error reply
    /// naming the tool, and the dispatch itself returns Ok so the runtime
    /// removes the in-flight entry instead of stranding it.
    #[tokio::test]
    async fn a_panicking_host_tool_provider_answers_an_error_reply() {
        let (writer, mut lines) = SharedWriter::test_stub();
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            Some(Arc::new(PanickingProvider)),
            HashMap::new(),
            Arc::new(parking_lot::RwLock::new(String::new())),
        );

        let req = ControlRequest {
            ty: ControlRequestType::ControlRequest,
            request_id: Some("req-host-panic".to_owned()),
            request: ControlRequestKind::HostToolCall {
                name: "vault__get".to_owned(),
                input: serde_json::json!({}),
                tool_use_id: Some("toolu_panic".to_owned()),
            },
        };
        handle.dispatch(req).await.expect("the panic is caught and the call is answered");

        let line = lines.recv().await.expect("a control_response was written");
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(v["type"], "control_response");
        assert_eq!(v["response"]["subtype"], "success");
        assert_eq!(v["response"]["request_id"], "req-host-panic");
        assert_eq!(v["response"]["response"]["is_error"], true);
        let text = v["response"]["response"]["content"][0]["text"]
            .as_str()
            .expect("the error reply carries a text block");
        assert!(text.contains("vault__get"), "the reply names the tool: {text}");
        assert!(text.contains("panicked"), "the reply says the provider panicked: {text}");
    }

    /// The auto-approve predicate short-circuits the permission flow: a
    /// matching tool name is allowed without invoking the callback.
    #[tokio::test]
    async fn auto_approve_predicate_allows_without_calling_the_callback() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_cb = Arc::clone(&calls);
        let callback = move |_ctx: forge_primitives::ToolPermissionContext| {
            let calls = Arc::clone(&calls_for_cb);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                forge_primitives::PermissionDecision::deny("callback must not run")
            }
        };
        let (writer, mut lines) = SharedWriter::test_stub();
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            Some(Arc::new(callback)),
            Some(Arc::new(|name: &str| name == "agents__whoami")),
            None,
            HashMap::new(),
            Arc::new(parking_lot::RwLock::new(String::new())),
        );

        handle
            .dispatch(can_use_tool_request("req-auto-1", "agents__whoami"))
            .await
            .expect("the request is answered");

        let line = lines.recv().await.expect("a control_response was written");
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(v["response"]["subtype"], "success");
        assert_eq!(v["response"]["request_id"], "req-auto-1");
        assert_eq!(v["response"]["response"]["behavior"], "allow");
        assert_eq!(v["response"]["response"]["updatedInput"], serde_json::json!({"probe": true}));
        assert_eq!(
            calls.load(Ordering::SeqCst),
            0,
            "a matching auto-approve predicate skips the callback"
        );
    }

    /// A tool name the predicate does not match still goes through the
    /// can_use_tool callback, so the fast-path is not a blanket allow.
    #[tokio::test]
    async fn auto_approve_predicate_falls_through_to_the_callback_for_other_tools() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let calls = Arc::new(AtomicUsize::new(0));
        let calls_for_cb = Arc::clone(&calls);
        let callback = move |_ctx: forge_primitives::ToolPermissionContext| {
            let calls = Arc::clone(&calls_for_cb);
            async move {
                calls.fetch_add(1, Ordering::SeqCst);
                forge_primitives::PermissionDecision::allow()
            }
        };
        let (writer, mut lines) = SharedWriter::test_stub();
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            Some(Arc::new(callback)),
            Some(Arc::new(|name: &str| name == "agents__whoami")),
            None,
            HashMap::new(),
            Arc::new(parking_lot::RwLock::new(String::new())),
        );

        handle
            .dispatch(can_use_tool_request("req-auto-2", "Bash"))
            .await
            .expect("the request is answered");

        let line = lines.recv().await.expect("a control_response was written");
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(v["response"]["request_id"], "req-auto-2");
        assert_eq!(v["response"]["response"]["behavior"], "allow");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "a non-matching tool falls through to the callback"
        );
    }

    /// The `permission_suggestions` a `can_use_tool` request carries reach
    /// the callback unpacked on `ToolPermissionContext.suggestions`.
    #[tokio::test]
    async fn can_use_tool_suggestions_reach_the_callback() {
        let captured: Arc<parking_lot::Mutex<Option<forge_primitives::ToolPermissionContext>>> =
            Arc::new(parking_lot::Mutex::new(None));
        let captured_for_cb = Arc::clone(&captured);
        let callback = move |ctx: forge_primitives::ToolPermissionContext| {
            let captured = Arc::clone(&captured_for_cb);
            async move {
                *captured.lock() = Some(ctx);
                forge_primitives::PermissionDecision::allow()
            }
        };
        let (writer, mut lines) = SharedWriter::test_stub();
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            Some(Arc::new(callback)),
            None,
            None,
            HashMap::new(),
            Arc::new(parking_lot::RwLock::new(String::new())),
        );
        let req: ControlRequest = serde_json::from_value(serde_json::json!({
            "type": "control_request",
            "request_id": "req-suggestions-1",
            "request": {
                "subtype": "can_use_tool",
                "tool_name": "Bash",
                "input": {"command": "git status"},
                "permission_suggestions": [{
                    "type": "addRules",
                    "rules": [{"toolName": "Bash", "ruleContent": "git status"}],
                    "behavior": "allow",
                    "destination": "session"
                }],
                "tool_use_id": "tu_suggestions_1"
            }
        }))
        .expect("the can_use_tool request decodes");

        handle.dispatch(req).await.expect("the request is answered");

        let line = lines.recv().await.expect("a control_response was written");
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(v["response"]["subtype"], "success");
        assert_eq!(v["response"]["response"]["behavior"], "allow");

        let ctx = captured.lock().take().expect("the callback received the context");
        assert_eq!(ctx.tool_name, "Bash");
        assert_eq!(ctx.tool_use_id, "tu_suggestions_1");
        assert_eq!(ctx.suggestions.len(), 1, "the single suggestion reaches the callback");
        assert_eq!(
            ctx.suggestions[0],
            forge_primitives::PermissionUpdate::AddRules {
                rules: vec![forge_primitives::PermissionRuleValue {
                    tool_name: "Bash".to_owned(),
                    rule_content: Some("git status".to_owned()),
                }],
                behavior: forge_primitives::PermissionBehavior::Allow,
                destination: forge_primitives::PermissionUpdateDestination::Session,
            },
            "the suggestion's fields survive decode"
        );
    }

    /// A request with an absent `permission_suggestions` key, or an empty
    /// list, reaches the callback with an empty suggestions list.
    #[tokio::test]
    async fn can_use_tool_without_suggestions_reaches_the_callback_empty() {
        for (case, request) in [
            (
                "absent",
                serde_json::json!({
                    "type": "control_request",
                    "request_id": "req-no-suggestions-absent",
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "Bash",
                        "input": {"command": "git status"},
                        "tool_use_id": "tu_no_suggestions"
                    }
                }),
            ),
            (
                "empty list",
                serde_json::json!({
                    "type": "control_request",
                    "request_id": "req-no-suggestions-empty",
                    "request": {
                        "subtype": "can_use_tool",
                        "tool_name": "Bash",
                        "input": {"command": "git status"},
                        "permission_suggestions": [],
                        "tool_use_id": "tu_no_suggestions"
                    }
                }),
            ),
        ] {
            let captured: Arc<parking_lot::Mutex<Option<forge_primitives::ToolPermissionContext>>> =
                Arc::new(parking_lot::Mutex::new(None));
            let captured_for_cb = Arc::clone(&captured);
            let callback = move |ctx: forge_primitives::ToolPermissionContext| {
                let captured = Arc::clone(&captured_for_cb);
                async move {
                    *captured.lock() = Some(ctx);
                    forge_primitives::PermissionDecision::allow()
                }
            };
            let (writer, mut lines) = SharedWriter::test_stub();
            let handle = ControlDispatchHandle::new(
                Arc::new(writer),
                Some(Arc::new(callback)),
                None,
                None,
                HashMap::new(),
                Arc::new(parking_lot::RwLock::new(String::new())),
            );
            let req: ControlRequest =
                serde_json::from_value(request).expect("the can_use_tool request decodes");

            handle.dispatch(req).await.expect("the request is answered");

            let line = lines.recv().await.expect("a control_response was written");
            let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
            assert_eq!(v["response"]["subtype"], "success", "{case}");
            let ctx = captured.lock().take().expect("the callback received the context");
            assert!(ctx.suggestions.is_empty(), "{case}: suggestions must be empty");
        }
    }

    /// A panic escaping a callback must be caught at dispatch: the CLI
    /// receives an error control_response naming the panic, and the
    /// dispatch returns Ok so the detached task finishes normally.
    async fn assert_panic_is_answered_as_error(
        handle: &ControlDispatchHandle,
        lines: &mut tokio::sync::mpsc::UnboundedReceiver<String>,
        req: ControlRequest,
        expected_request_id: &str,
        panic_message: &str,
    ) {
        handle.dispatch(req).await.expect("the caught panic is answered, not an unwind");
        let line = tokio::time::timeout(std::time::Duration::from_secs(5), lines.recv())
            .await
            .expect("error control_response written within 5s")
            .expect("an error control_response was written");
        let v: serde_json::Value = serde_json::from_str(&line).expect("valid json line");
        assert_eq!(v["type"], "control_response");
        assert_eq!(v["response"]["subtype"], "error");
        assert_eq!(v["response"]["request_id"], expected_request_id);
        let error = v["response"]["error"].as_str().expect("the error response carries text");
        assert!(error.contains("panicked"), "the error says the handler panicked: {error}");
        assert!(error.contains(panic_message), "the error carries the panic payload: {error}");
    }

    /// A panicking `can_use_tool` callback still answers the CLI with an
    /// error control_response naming the panic instead of unwinding.
    #[tokio::test]
    async fn a_panicking_can_use_tool_callback_answers_an_error_and_does_not_unwind() {
        async fn panicking_callback(
            _ctx: forge_primitives::ToolPermissionContext,
        ) -> forge_primitives::PermissionDecision {
            panic!("permission callback exploded");
        }

        let (writer, mut lines) = SharedWriter::test_stub();
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            Some(Arc::new(panicking_callback)),
            None,
            None,
            HashMap::new(),
            Arc::new(parking_lot::RwLock::new(String::new())),
        );

        assert_panic_is_answered_as_error(
            &handle,
            &mut lines,
            can_use_tool_request("req-can-use-panic", "Bash"),
            "req-can-use-panic",
            "permission callback exploded",
        )
        .await;
    }

    /// A panicking hook callback still answers the CLI with an error
    /// control_response naming the panic instead of unwinding.
    #[tokio::test]
    async fn a_panicking_hook_callback_answers_an_error_and_does_not_unwind() {
        let (writer, mut lines) = SharedWriter::test_stub();
        let mut hook_callbacks: HashMap<String, Arc<dyn ErasedHookCallback>> = HashMap::new();
        hook_callbacks.insert("hook-panic-1".to_owned(), Arc::new(PanickingHookCallback));
        let handle = ControlDispatchHandle::new(
            Arc::new(writer),
            None,
            None,
            None,
            hook_callbacks,
            Arc::new(parking_lot::RwLock::new(String::new())),
        );
        let req: ControlRequest = serde_json::from_value(serde_json::json!({
            "type": "control_request",
            "request_id": "req-hook-panic",
            "request": {
                "subtype": "hook_callback",
                "callback_id": "hook-panic-1",
                "input": {"hook_event_name": "PreToolUse", "tool_name": "Bash"}
            }
        }))
        .expect("the hook_callback request decodes");

        assert_panic_is_answered_as_error(
            &handle,
            &mut lines,
            req,
            "req-hook-panic",
            "hook callback exploded",
        )
        .await;
    }
}
