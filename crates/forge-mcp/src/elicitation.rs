//! The external MCP client's elicitation surface: URL elicitation over a tool
//! call's `-32042` error (hooks, host dialog, retry loop) and the
//! server-initiated elicitation/roots request handling, including the
//! installed [`ElicitationContext`], completion rows and workspace roots.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};
use tokio::process::ChildStdin;

use crate::call::{AbortEntry, ConnectionActivity, ServerRequestClaim, StagedStopSignal};
use crate::config::connect_budget;
use crate::host::{
    AskCanceller, ElicitationHook, ElicitationResultHook, HookCancel, HookEvent, Host, LiveSession,
    LiveSessionCell, elicitation_input, elicitation_result_input,
};
use crate::tools::ToolsChanged;
use crate::transport::remote::RemoteWire;
use crate::transport::stdio::{StdioTeardown, ToolCallError, response_key, write_stdin_line};

/// The JSON-RPC error code a server answers a `tools/call` with when the user
/// must open a URL before the call can run.
pub(crate) const URL_ELICITATION_REQUIRED: i64 = -32042;
/// The reference's retry bound: attempts 0, 1 and 2 may open a dialog; the
/// error on the fourth call is thrown before any dialog.
pub(crate) const URL_ELICITATION_RETRY_CAP: usize = 3;

/// One validated URL elicitation from a `-32042` error's `data.elicitations`.
pub(crate) struct UrlElicitation {
    message: String,
    elicitation_id: String,
    url: String,
    /// The dialog display members from the entry's `_meta`, extracted the same
    /// way the reference reads them off `params._meta`.
    display_fields: Vec<(&'static str, String)>,
}

/// The URL elicitations a `-32042` error carries, keeping only entries that
/// pass the reference's URL params schema: `mode: "url"`, string `message`,
/// string `elicitationId` and a `url` that parses as a URL.
pub(crate) fn url_elicitations(error: &ToolCallError) -> Vec<UrlElicitation> {
    let Some(entries) = error
        .data
        .as_ref()
        .and_then(Value::as_object)
        .and_then(|data| data.get("elicitations"))
        .and_then(Value::as_array)
    else {
        return Vec::new();
    };
    let mut parsed = Vec::new();
    for entry in entries {
        let Some(fields) = entry.as_object() else {
            continue;
        };
        if fields.get("mode").and_then(Value::as_str) != Some("url") {
            continue;
        }
        let Some(message) = fields.get("message").and_then(Value::as_str) else {
            continue;
        };
        let Some(elicitation_id) = fields.get("elicitationId").and_then(Value::as_str) else {
            continue;
        };
        let Some(url) = fields.get("url").and_then(Value::as_str) else {
            continue;
        };
        if reqwest::Url::parse(url).is_err() {
            continue;
        }
        parsed.push(UrlElicitation {
            message: message.to_owned(),
            elicitation_id: elicitation_id.to_owned(),
            url: url.to_owned(),
            display_fields: permission_display_fields(entry),
        });
    }
    parsed
}

/// The placeholder a URL over the reference's relay cap becomes in the plain
/// `mcp_call` error, where the caller can retry from the terminal.
pub(crate) const ELICITATION_URL_TOO_LONG: &str =
    "[elicitation URL too long to relay \u{2014} re-run this call in the terminal]";
/// The shorter placeholder the reference and the staged callback use.
pub(crate) const ELICITATION_URL_TOO_LONG_SHORT: &str = "[elicitation URL too long to relay]";

/// Where the URL-elicitation loop asks for the user's answer.
#[derive(Clone, Copy)]
pub(crate) enum UrlElicitationDialog {
    /// Ask the host over the control bridge, as the model-facing tool call
    /// does.
    Host,
    /// The control `mcp_call` path has no dialog: the answer is `cancel`.
    None,
}

/// The live session fields an elicitation hook input carries: the id and
/// transcript path swap with `/clear`, the cwd can move by `set_cwd`, and the
/// prompt id is empty when none is active.
pub(crate) struct ElicitationHookSession {
    live: LiveSession,
    cwd: PathBuf,
    prompt_id: Option<String>,
}

pub(crate) fn elicitation_hook_session(core: &ElicitationCore) -> ElicitationHookSession {
    let cwd = core
        .live_cwd
        .lock()
        .map_or_else(|poisoned| poisoned.into_inner().clone(), |cwd| cwd.clone());
    let prompt_id = core.prompt_id.lock().ok().and_then(|id| (!id.is_empty()).then(|| id.clone()));
    ElicitationHookSession { live: context_live_session(core), cwd, prompt_id }
}

/// Runs the `Elicitation` hook for one URL elicitation, matching the
/// reference: a blocking run answers `decline`, otherwise the last hook answer
/// wins; no context or no answer is `None`.
pub(crate) async fn url_elicitation_hook(
    host: &Host,
    server: &str,
    elicitation: &UrlElicitation,
    cancel: Option<&HookCancel>,
) -> Option<(String, Option<Value>)> {
    let state = host.elicitation_state();
    let core = state.context.get()?;
    let session = elicitation_hook_session(core);
    let input = elicitation_input(ElicitationHook {
        session_id: &session.live.id,
        transcript_path: &session.live.transcript_path,
        cwd: &session.cwd,
        prompt_id: session.prompt_id.as_deref(),
        permission_mode: None,
        server_name: server,
        message: &elicitation.message,
        mode: "url",
        url: Some(&elicitation.url),
        elicitation_id: Some(&elicitation.elicitation_id),
        requested_schema: None,
    });
    let runs =
        host.hooks().run_event(HookEvent::Elicitation, server, &input, &session.cwd, cancel).await;
    let mut blocked = false;
    let mut answer: Option<(String, Option<Value>)> = None;
    for run in runs {
        if run.exit_code == Some(2) || run.blocking_error {
            blocked = true;
        }
        if let Some((action, content)) = run.elicitation_response.clone() {
            answer = Some((action, content));
        }
    }
    if blocked {
        return Some(("decline".to_owned(), None));
    }
    answer
}

/// Runs the `ElicitationResult` hook over one URL-elicitation answer,
/// matching the reference: a blocking run answers `decline`; an answer replaces
/// the action and any non-null content; otherwise the original answer stands.
pub(crate) async fn url_elicitation_result_hook(
    host: &Host,
    server: &str,
    elicitation: &UrlElicitation,
    action: String,
    content: Option<Value>,
    cancel: Option<&HookCancel>,
) -> (String, Option<Value>) {
    let state = host.elicitation_state();
    let Some(core) = state.context.get() else {
        return (action, content);
    };
    let session = elicitation_hook_session(core);
    let input = elicitation_result_input(ElicitationResultHook {
        session_id: &session.live.id,
        transcript_path: &session.live.transcript_path,
        cwd: &session.cwd,
        prompt_id: session.prompt_id.as_deref(),
        permission_mode: None,
        server_name: server,
        elicitation_id: Some(&elicitation.elicitation_id),
        mode: "url",
        action: &action,
        content: content.as_ref(),
    });
    let runs = host
        .hooks()
        .run_event(HookEvent::ElicitationResult, server, &input, &session.cwd, cancel)
        .await;
    let mut blocked = false;
    let mut action = action;
    let mut content = content;
    for run in runs {
        if run.exit_code == Some(2) || run.blocking_error {
            blocked = true;
        }
        if let Some((next_action, next_content)) = run.elicitation_response.clone() {
            action = next_action;
            if let Some(next_content) = next_content.filter(|value| !value.is_null()) {
                content = Some(next_content);
            }
        }
    }
    if blocked {
        return ("decline".to_owned(), None);
    }
    (action, content)
}

/// Asks the host to show one URL elicitation dialog over the control channel,
/// returning its `(action, content)`. No control channel, no answer or no
/// action is the reference's default `cancel`.
pub(crate) async fn url_elicitation_dialog(
    host: &Host,
    server: &str,
    elicitation: &UrlElicitation,
) -> (String, Option<Value>) {
    let mut action = "cancel".to_owned();
    let mut content = None;
    let Some(channel) = host.control().control_channel() else {
        return (action, content);
    };
    let mut request = json!({
        "subtype": "elicitation",
        "mcp_server_name": server,
        "message": elicitation.message,
        "mode": "url",
        "url": elicitation.url,
        "elicitation_id": elicitation.elicitation_id,
    });
    for (target, value) in &elicitation.display_fields {
        request[*target] = json!(value);
    }
    let Some(answer) = channel.ask(request).await else {
        return (action, content);
    };
    if answer.subtype == "success"
        && let Some(Value::Object(fields)) = answer.response.as_ref()
    {
        if let Some(next) = fields.get("action").and_then(Value::as_str) {
            next.clone_into(&mut action);
        }
        content = fields.get("content").cloned();
    }
    (action, content)
}

/// The declined wrapper result when a hook or the user does not accept a URL
/// elicitation.
pub(crate) fn url_elicitation_declined(tool: &str, actor: &str, action: &str, url: &str) -> Value {
    let outcome = if action == "decline" { "declined".to_owned() } else { format!("{action}ed") };
    let sentence = format!(
        "URL elicitation was {outcome} by {actor}. The tool \"{tool}\" could not complete because it requires the user to open a URL."
    );
    json!({
        "content": sentence,
        "urlElicitationDeclined": {"url": url},
        "isError": true,
    })
}

/// What the URL-elicitation loop does after one failed attempt.
pub(crate) enum UrlElicitationStep {
    /// Every valid elicitation was accepted: call the tool again.
    Retry,
    /// A hook or the dialog did not accept: the declined wrapper result.
    Declined(Value),
    /// The error is not handled or the retry cap is reached: throw it.
    Throw(ToolCallError),
}

/// Aborts the request's hook-cancel monitor when the request ends.
pub(crate) struct HookCancelMonitor {
    pub(crate) task: tokio::task::JoinHandle<()>,
    pub(crate) stop: StagedStopSignal,
}

impl Drop for HookCancelMonitor {
    fn drop(&mut self) {
        self.task.abort();
        // A request that ends with a stop latched or its abort already set
        // must fire the hook-cancel signal even when the monitor task never
        // ran on this runtime and the exiting path did not poll the latch.
        if self.stop.current().is_some() || self.stop.abort_reason().is_some() {
            self.stop.cancel().fire();
        }
    }
}

/// Handles one attempt's error for the model-facing call and both control
/// `mcp_call` paths: a `-32042` error runs the hook/dialog step for each valid
/// URL elicitation, up to the retry cap. An abort or an expired staged
/// deadline that lands during a hook or Host dialog fires the request's
/// hook-cancel signal (killing a running command hook's child, including one
/// that backgrounded itself out of its event await) and ends the step as the
/// dialog-less cancel path's decline: the reference runs the hook under the
/// aborted signal, so the hook's answer is not adopted and the `cancel`
/// default is what the user-actor sentence reports.
pub(crate) async fn url_elicitation_step(
    host: &Host,
    server: &str,
    tool: &str,
    dialog: UrlElicitationDialog,
    stop: Option<&StagedStopSignal>,
    error: ToolCallError,
    retries: &mut usize,
) -> UrlElicitationStep {
    if error.code != Some(URL_ELICITATION_REQUIRED) {
        return UrlElicitationStep::Throw(error);
    }
    if *retries >= URL_ELICITATION_RETRY_CAP {
        return UrlElicitationStep::Throw(error);
    }
    let elicitations = url_elicitations(&error);
    if elicitations.is_empty() {
        return UrlElicitationStep::Throw(error);
    }
    for elicitation in &elicitations {
        let cancelled = || {
            UrlElicitationStep::Declined(url_elicitation_declined(
                tool,
                "the user",
                "cancel",
                &elicitation.url,
            ))
        };
        // A stopped request spawns neither a hook nor the dialog: the
        // reference's hook runner answers an empty run list for an already
        // aborted signal.
        if stop.is_some_and(StagedStopSignal::is_stopped) {
            return cancelled();
        }
        // The request's cancel signal fires when the request aborts or its
        // staged deadline passes, so a running command hook is killed rather
        // than awaited to its own timeout, and a hook that backgrounded itself
        // still observes the signal after its event await returned.
        let hook = match stop {
            Some(stop) => {
                let cancel = stop.cancel();
                let mut hook =
                    std::pin::pin!(url_elicitation_hook(host, server, elicitation, Some(&cancel)));
                let mut stopped = std::pin::pin!(stop.stopped());
                tokio::select! {
                    biased;
                    _ = &mut stopped => {
                        // Kill the hook's child through the cancel signal, then
                        // await the same future to completion (discarding its
                        // answer) so nothing outlives the response. Polling
                        // the stop first keeps an already-stopped request from
                        // launching the hook at all.
                        cancel.fire();
                        let _ = (&mut hook).await;
                        None
                    }
                    answer = &mut hook => Some(answer),
                }
            }
            None => Some(url_elicitation_hook(host, server, elicitation, None).await),
        };
        let Some(hook_answer) = hook else {
            return cancelled();
        };
        if stop.is_some_and(StagedStopSignal::is_stopped) {
            return cancelled();
        }
        if let Some((action, _content)) = hook_answer {
            if action != "accept" {
                return UrlElicitationStep::Declined(url_elicitation_declined(
                    tool,
                    "a hook",
                    &action,
                    &elicitation.url,
                ));
            }
            continue;
        }
        if stop.is_some_and(StagedStopSignal::is_stopped) {
            return cancelled();
        }
        let dialog_answer = match dialog {
            UrlElicitationDialog::Host => match stop {
                Some(stop) => {
                    let mut dialog_future =
                        std::pin::pin!(url_elicitation_dialog(host, server, elicitation));
                    let mut stopped = std::pin::pin!(stop.stopped());
                    tokio::select! {
                        biased;
                        _ = &mut stopped => {
                            let _ = (&mut dialog_future).await;
                            None
                        }
                        answer = &mut dialog_future => Some(answer),
                    }
                }
                None => Some(url_elicitation_dialog(host, server, elicitation).await),
            },
            UrlElicitationDialog::None => Some(("cancel".to_owned(), None)),
        };
        let Some((action, content)) = dialog_answer else {
            return cancelled();
        };
        if stop.is_some_and(StagedStopSignal::is_stopped) {
            return cancelled();
        }
        let result_answer = match stop {
            Some(stop) => {
                let cancel = stop.cancel();
                let mut result_hook = std::pin::pin!(url_elicitation_result_hook(
                    host,
                    server,
                    elicitation,
                    action,
                    content,
                    Some(&cancel)
                ));
                let mut stopped = std::pin::pin!(stop.stopped());
                tokio::select! {
                    biased;
                    _ = &mut stopped => {
                        cancel.fire();
                        let _ = (&mut result_hook).await;
                        None
                    }
                    answer = &mut result_hook => Some(answer),
                }
            }
            None => Some(
                url_elicitation_result_hook(host, server, elicitation, action, content, None).await,
            ),
        };
        let Some((action, _content)) = result_answer else {
            return cancelled();
        };
        if stop.is_some_and(StagedStopSignal::is_stopped) {
            return cancelled();
        }
        if action != "accept" {
            return UrlElicitationStep::Declined(url_elicitation_declined(
                tool,
                "the user",
                &action,
                &elicitation.url,
            ));
        }
    }
    *retries += 1;
    UrlElicitationStep::Retry
}

/// Runs one MCP tool call under the reference's URL-elicitation retry loop: a
/// `-32042` error runs the hook/dialog step per valid elicitation and, once
/// every one is accepted, calls the tool again up to the retry cap.
pub(crate) async fn call_with_url_elicitation_retry<F, Fut>(
    host: &Host,
    server: &str,
    tool: &str,
    dialog: UrlElicitationDialog,
    stop: Option<&StagedStopSignal>,
    mut call: F,
) -> Result<Value, ToolCallError>
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = Result<Value, ToolCallError>>,
{
    let mut retries = 0usize;
    loop {
        match call().await {
            Ok(result) => return Ok(result),
            Err(error) => {
                match url_elicitation_step(host, server, tool, dialog, stop, error, &mut retries)
                    .await
                {
                    UrlElicitationStep::Retry => {}
                    UrlElicitationStep::Declined(result) => return Ok(result),
                    UrlElicitationStep::Throw(error) => return Err(error),
                }
            }
        }
    }
}

/// The reference's URL relay limit: a URL is relayed only when its UTF-16
/// length fits the 16384 cap and, after stripping invisible glyphs to a fixed
/// point (at most 64 rounds), its code-point count is at most 8192; otherwise `None`.
pub(crate) fn sanitize_elicitation_url(url: &str) -> Option<String> {
    if url.encode_utf16().count() > 16_384 {
        return None;
    }
    let mut current = url.to_owned();
    for _ in 0..64 {
        let next = crate::support::invisible_glyph_pattern().replace_all(&current, "").into_owned();
        if next == current {
            return (next.chars().count() <= 8192).then_some(next);
        }
        current = next;
    }
    None
}

/// The reference's URL summary: up to three sanitized URLs joined with ", ",
/// then the count of any remaining ones.
pub(crate) fn format_elicitation_urls(urls: &[String]) -> String {
    let shown: Vec<String> = urls
        .iter()
        .take(3)
        .map(|url| {
            sanitize_elicitation_url(url)
                .unwrap_or_else(|| ELICITATION_URL_TOO_LONG_SHORT.to_owned())
        })
        .collect();
    let mut joined = shown.join(", ");
    if urls.len() > 3 {
        let _ = write!(
            joined,
            " \u{2026}and {} more \u{2014} re-run in the terminal to see all",
            urls.len() - 3
        );
    }
    joined
}

/// The plain `mcp_call` control error for the wrapper's declined result.
pub(crate) fn control_declined_message(result: &Value) -> String {
    let url = result
        .get("urlElicitationDeclined")
        .and_then(|declined| declined.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    let shown =
        sanitize_elicitation_url(url).unwrap_or_else(|| ELICITATION_URL_TOO_LONG.to_owned());
    let mut message = format!("URL elicitation required (open URL, then retry mcp_call): {shown}");
    if let Some(content) = result.get("content").and_then(Value::as_str) {
        let _ = write!(message, " \u{2014} {content}");
    }
    message
}

/// The plain `mcp_call` control error for a thrown `-32042`: the valid URLs it
/// carried (up to three) and the truncated message, or the no-URL wording.
pub(crate) fn control_required_message(error: &ToolCallError) -> String {
    let urls: Vec<String> =
        url_elicitations(error).into_iter().map(|elicitation| elicitation.url).collect();
    let detail = crate::support::truncate_control_error(&error.message);
    if urls.is_empty() {
        format!("URL elicitation required (no URL in error data): {detail}")
    } else {
        format!(
            "URL elicitation required (open URL, then retry mcp_call): {} \u{2014} {detail}",
            format_elicitation_urls(&urls)
        )
    }
}

/// The session context an MCP server request's hooks read
/// (`elicitation/create`). Installed into a host once at the first turn; the
/// first install on that host wins.
pub struct ElicitationContext {
    pub host: Host,
    /// The live session's id and transcript path: `/clear` swaps both together.
    pub live_session: LiveSessionCell,
    /// The session cwd shared handle, updated on a cwd move (`set_cwd`).
    pub live_cwd: std::sync::Arc<std::sync::Mutex<std::path::PathBuf>>,
    /// The active prompt id shared handle, empty when no prompt is active.
    pub prompt_id: std::sync::Arc<std::sync::Mutex<String>>,
}

/// The installed context's fields, without a host clone, so the host's own
/// elicitation state cannot hold the host.
pub(crate) struct ElicitationCore {
    live_session: LiveSessionCell,
    live_cwd: std::sync::Arc<std::sync::Mutex<PathBuf>>,
    prompt_id: std::sync::Arc<std::sync::Mutex<String>>,
}

/// One host's elicitation state: the installed hook context, the completion
/// rows held until the turn's recorder exists, the turn-recording flag and
/// the additional workspace roots `roots/list` reports. Per host, so one
/// process serving many sessions does not mix any of them.
#[derive(Default)]
pub(crate) struct ElicitationState {
    context: std::sync::OnceLock<ElicitationCore>,
    pending: std::sync::Mutex<Vec<(String, Value)>>,
    streamed: std::sync::Mutex<Vec<Value>>,
    turn_recording: std::sync::atomic::AtomicBool,
    workspace_roots: std::sync::RwLock<Vec<PathBuf>>,
}

/// The most completions held across the connect window, so a flooding server
/// cannot grow the buffer without bound.
const PENDING_ELICITATION_CAP: usize = 256;

/// The live session of an installed context.
fn context_live_session(core: &ElicitationCore) -> LiveSession {
    core.live_session
        .lock()
        .map_or_else(|poisoned| poisoned.into_inner().clone(), |live| live.clone())
}

/// The completions held on `host` until the first turn's recorder exists, in
/// arrival order, drained.
pub fn take_pending_elicitation_completions(host: &Host) -> Vec<(String, Value)> {
    let mut pending =
        host.elicitation_state().pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::take(&mut *pending)
}

/// The rows already streamed during the turn on `host`, in arrival order,
/// drained.
pub fn take_streamed_elicitation_completions(host: &Host) -> Vec<Value> {
    let mut streamed =
        host.elicitation_state().streamed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    std::mem::take(&mut *streamed)
}

pub(crate) fn hold_streamed_elicitation_completion(host: &Host, row: Value) {
    let mut streamed =
        host.elicitation_state().streamed.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if streamed.len() < PENDING_ELICITATION_CAP {
        streamed.push(row);
    }
}

/// Marks the first turn's transcript recorder live on `host`: completions
/// arriving from here on are streamed as they come.
pub fn note_turn_recording(host: &Host) {
    host.elicitation_state().turn_recording.store(true, std::sync::atomic::Ordering::SeqCst);
}

/// The `system:elicitation_complete` row a server's notification answers.
pub fn elicitation_complete_row(server: &str, params: &Value, session_id: &str) -> Value {
    json!({
        "type": "system",
        "subtype": "elicitation_complete",
        "mcp_server_name": server,
        "elicitation_id": params.get("elicitationId").cloned().unwrap_or(Value::Null),
        "uuid": uuid::Uuid::new_v4().to_string(),
        "session_id": session_id,
    })
}

/// Installs the elicitation hook context into `context.host`'s state; the
/// first install on that host wins. Held completions are drained by the first
/// turn, once its recorder exists.
pub fn install_elicitation_context(context: ElicitationContext) {
    let ElicitationContext { host, live_session, live_cwd, prompt_id } = context;
    let _ =
        host.elicitation_state().context.set(ElicitationCore { live_session, live_cwd, prompt_id });
}

/// Holds a completion on `host` that arrived before the first turn's recorder
/// existed.
pub(crate) fn hold_elicitation_complete(host: &Host, server: &str, params: &Value) {
    let mut pending =
        host.elicitation_state().pending.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    if pending.len() < PENDING_ELICITATION_CAP {
        pending.push((server.to_owned(), params.clone()));
    }
}

/// The refusal a URL-mode `elicitation/create` gets: the reference's client
/// advertises `capabilities.elicitation` without `url`, so its own client
/// rejects the request before any hook or dialog runs (measured 2026-11-22
/// over stdio and SSE: -32602 with this sentence, no hook inputs, no control
/// request).
pub(crate) const URL_ELICITATION_UNSUPPORTED: (i64, &str) =
    (-32602, "Client does not support URL-mode elicitation requests");

/// The reference's display members an elicitation dialog carries from
/// `params._meta["anthropic/permissionDisplay"]`. Only string-valued
/// members are sent, empty strings included.
pub(crate) fn permission_display_fields(params: &Value) -> Vec<(&'static str, String)> {
    let Some(display) = params
        .get("_meta")
        .and_then(|meta| meta.get("anthropic/permissionDisplay"))
        .and_then(Value::as_object)
    else {
        return Vec::new();
    };
    [("title", "title"), ("displayName", "display_name"), ("description", "description")]
        .into_iter()
        .filter_map(|(source, target)| {
            display.get(source).and_then(Value::as_str).map(|value| (target, value.to_owned()))
        })
        .collect()
}

/// A canceller wrapper shared by both abort latches of one attach: the host
/// canceller runs at most once, whichever latch fires first. The slot is
/// taken under the mutex and the host cancel runs while the lock is held, so
/// a second latch's abort blocks until the first withdrawal completed.
struct OnceCanceller {
    canceller: std::sync::Mutex<Option<std::sync::Arc<dyn AskCanceller>>>,
}

impl AskCanceller for OnceCanceller {
    fn cancel(&self) {
        let mut slot = self.canceller.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(canceller) = slot.take() {
            canceller.cancel();
        }
    }
}

/// The abort latches of one server-request elicitation dialog: `settle` is the
/// active-call watchdog latch (`None` when no tool call is active) and
/// `handler` is the reference's per-request handler controller. Either latch
/// withdraws the pending ask through its canceller; only `handler` suppresses
/// the server reply.
pub(crate) struct ElicitationAbort {
    settle: Option<std::sync::Arc<AbortEntry>>,
    handler: std::sync::Arc<AbortEntry>,
    once: std::sync::OnceLock<std::sync::Arc<OnceCanceller>>,
}

impl ElicitationAbort {
    pub(crate) fn new(
        settle: Option<std::sync::Arc<AbortEntry>>,
        handler: std::sync::Arc<AbortEntry>,
    ) -> Self {
        Self { settle, handler, once: std::sync::OnceLock::new() }
    }

    /// Attaches the dialog's pending-ask canceller to both latches; an attach
    /// to an already-aborted latch withdraws the ask now. Both latches present
    /// the same once-guarded wrapper, so the ask is cancelled at most once per
    /// attach across both latches and a second abort blocks until the first
    /// withdrawal completed. A handler answering after an abort calls
    /// `withdraw_now` so its reply waits for the withdrawal; the host
    /// canceller still runs at most once.
    pub(crate) fn attach(&self, canceller: std::sync::Arc<dyn AskCanceller>) {
        let once = std::sync::Arc::new(OnceCanceller {
            canceller: std::sync::Mutex::new(Some(canceller)),
        });
        let _ = self.once.set(std::sync::Arc::clone(&once));
        let once: std::sync::Arc<dyn AskCanceller> = once;
        if let Some(settle) = &self.settle {
            settle.attach(std::sync::Arc::clone(&once));
        }
        self.handler.attach(once);
    }

    /// Waits for the attached ask's withdrawal: blocks while the winning
    /// latch's host cancel runs (or runs it when this call wins the race),
    /// and is a no-op once the withdrawal completed.
    pub(crate) fn withdraw_now(&self) {
        if let Some(once) = self.once.get() {
            once.cancel();
        }
    }

    /// Whether either latch has fired.
    pub(crate) fn is_aborted(&self) -> bool {
        self.handler.is_aborted() || self.settle.as_ref().is_some_and(|settle| settle.is_aborted())
    }

    /// Waits until either latch fires; with no active call, waits on the
    /// handler latch alone.
    pub(crate) async fn wait_aborted(&self) {
        match &self.settle {
            Some(settle) => {
                tokio::select! {
                    () = settle.wait_aborted() => {}
                    () = self.handler.wait_aborted() => {}
                }
            }
            None => self.handler.wait_aborted().await,
        }
    }
}

/// Claims one inbound server request (the reference's
/// `_requestHandlerAbortControllers` entry and, for `elicitation/create`, the
/// `activeCallWatchdogs` latch): the handler claim is the one registered and
/// returned, and the elicitation abort is `Some` only for `elicitation/create`.
/// The claim ties the handler latch to the handler task's lifetime; a newer
/// request reusing an id keeps its own latch.
pub(crate) fn claim_server_request(
    activity: &std::sync::Arc<ConnectionActivity>,
    method: &str,
    key: &str,
) -> (ServerRequestClaim, Option<ElicitationAbort>) {
    let claim = activity.begin_server_request(key);
    if method == "elicitation/create" {
        let settle = activity.call_settle_abort();
        let abort = ElicitationAbort::new(settle, claim.entry());
        (claim, Some(abort))
    } else {
        (claim, None)
    }
}

/// Handles one inbound `notifications/cancelled`: the named server request's
/// handler latch is aborted, withdrawing its pending dialog ask.
pub(crate) fn cancel_server_request_notification(activity: &ConnectionActivity, params: &Value) {
    if let Some(request_id) = params.get("requestId") {
        activity.cancel_server_request(&response_key(request_id));
    }
}

/// Aborts pending server-request handlers when the owning reader stops (the
/// reference's `_onclose` aborting every handler controller); held by
/// `stdio_reader`, `ws_reader` and the remote dispatcher, declared after the
/// owner's router close guard so a stopping reader withdraws pending asks
/// before the router close settles an in-flight call. `start_reader` awaits
/// the retired dispatcher before spawning a replacement and
/// `RemoteClient::drop` closes the activity before aborting it, so a retired
/// dispatcher cannot touch a newer generation.
pub(crate) struct PendingRequestAbortGuard(pub(crate) std::sync::Arc<ConnectionActivity>);

impl Drop for PendingRequestAbortGuard {
    fn drop(&mut self) {
        self.0.abort_server_requests();
    }
}

/// Answers a server's `elicitation/create` (measured): the Elicitation hook
/// first, whose answer returns without firing ElicitationResult; otherwise
/// the host dialog over `control_request` subtype `elicitation`, whose answer
/// feeds ElicitationResult (no host answer or a closed channel resolves
/// `cancel`). A hook's exit 2 denies (decline); an ElicitationResult exit 2
/// turns the response into decline. URL mode is the measured protocol error,
/// not a dialog. A server request racing the connection carries its abort
/// latches through `abort`: the handler latch suppresses the reply and either
/// latch withdraws the pending ask with `control_cancel_request`.
pub(crate) async fn elicitation_reply(
    host: &Host,
    server: &str,
    params: &Value,
    abort: Option<ElicitationAbort>,
) -> Result<Value, (i64, &'static str)> {
    if params.get("mode").and_then(Value::as_str) == Some("url") {
        return Err(URL_ELICITATION_UNSUPPORTED);
    }
    let state = host.elicitation_state();
    let Some(core) = state.context.get() else {
        return Ok(json!({"action": "cancel"}));
    };
    let mode = "form";
    let ElicitationHookSession { live, cwd, prompt_id } = elicitation_hook_session(core);
    let elicitation_id = params.get("elicitationId").and_then(Value::as_str);
    let request = |action: &str, content: Option<&Value>| {
        let mut reply = json!({"action": action});
        if let Some(content) = content {
            reply["content"] = content.clone();
        }
        reply
    };
    let mut hook_answer: Option<(String, Option<Value>)> = None;
    let mut blocked = false;
    // The Elicitation hook runs only when a settings hook or reference SDK
    // callback is configured; the no-hook path goes straight to the host
    // dialog.
    if host.hooks().has_event(HookEvent::Elicitation)
        || host.hooks().has_callback(HookEvent::Elicitation)
    {
        let input = elicitation_input(ElicitationHook {
            session_id: &live.id,
            transcript_path: &live.transcript_path,
            cwd: &cwd,
            prompt_id: prompt_id.as_deref(),
            permission_mode: None,
            server_name: server,
            message: params.get("message").and_then(Value::as_str).unwrap_or_default(),
            mode,
            url: params.get("url").and_then(Value::as_str),
            elicitation_id,
            requested_schema: Some(params.get("requestedSchema").unwrap_or(&Value::Null)),
        });
        let mut hook_run =
            host.hooks().run_event(HookEvent::Elicitation, server, &input, &cwd, None);
        let runs = match abort.as_ref() {
            Some(abort) => {
                // Either latch may already have fired when the handler starts
                // (the reader processed the whole delivery batch first). A
                // hook that has not finished at an abort has its answer
                // discarded: wait for it to finish and answer cancel without
                // adopting its answer.
                let mut aborted = abort.is_aborted();
                let runs = if aborted {
                    None
                } else {
                    tokio::select! {
                        biased;
                        runs = &mut hook_run => Some(runs),
                        () = abort.wait_aborted() => {
                            aborted = true;
                            None
                        }
                    }
                };
                if aborted {
                    // The reference lets the hook finish and discards its
                    // answer, with no dialog and no ElicitationResult.
                    let _ = hook_run.await;
                    return Ok(request("cancel", None));
                }
                runs
            }
            None => Some(hook_run.await),
        };
        if let Some(runs) = runs {
            for run in runs {
                if run.exit_code == Some(2) || run.blocking_error {
                    blocked = true;
                }
                if let Some((action, content)) = run.elicitation_response.clone() {
                    hook_answer = Some((action, content));
                }
            }
        }
    }
    if blocked {
        return Ok(request("decline", None));
    }
    if let Some((action, content)) = hook_answer {
        return Ok(request(&action, content.as_ref()));
    }
    // No hook answer: ask the host over the control channel. A host that does
    // not answer (a plain turn, or a reference SDK client without the dialog)
    // leaves the measured cancel; ElicitationResult runs over the answer
    // either way.
    let mut action = "cancel".to_owned();
    let mut dialog_content: Option<Value> = None;
    if let Some(channel) = host.control().control_channel() {
        let mut dialog = json!({
            "subtype": "elicitation",
            "mcp_server_name": server,
            "message": params.get("message").and_then(Value::as_str).unwrap_or_default(),
            "mode": mode,
            "requested_schema": params.get("requestedSchema").unwrap_or(&Value::Null),
        });
        if let Some(url) = params.get("url").and_then(Value::as_str) {
            dialog["url"] = json!(url);
        }
        if let Some(id) = elicitation_id {
            dialog["elicitation_id"] = json!(id);
        }
        for (target, value) in permission_display_fields(params) {
            dialog[target] = json!(value);
        }
        if let Some(mut started_ask) = channel.start_ask(dialog) {
            if let Some(abort) = abort.as_ref() {
                abort.attach(started_ask.canceller());
            }
            // An answer delivered before the dialog aborts resolves the ask:
            // re-check the receiver when the abort wakes the select, so an
            // answer that won the race is adopted even though the biased
            // select polls the abort first. A closed channel (the client
            // withdrew the dialog, or the caller's input ended) resolves with
            // no answer, and `answer` is not polled again once the receiver
            // completed.
            let (aborted, closed) = if let Some(abort) = abort.as_ref() {
                let mut aborted = false;
                let mut closed = false;
                loop {
                    if started_ask.answer_waiting() {
                        break;
                    }
                    tokio::select! {
                        biased;
                        () = abort.wait_aborted() => {
                            if !started_ask.answer_waiting() {
                                aborted = true;
                                break;
                            }
                        }
                        answered = started_ask.wait_answer() => {
                            closed = !answered;
                            break;
                        }
                    }
                }
                (aborted, closed)
            } else {
                let answered = started_ask.wait_answer().await;
                (false, !answered)
            };
            if aborted {
                // The aborting latch wakes the handler as soon as it takes the
                // canceller; wait for the shared withdrawal so the cancel reply
                // never precedes the host ask's withdrawal.
                if let Some(abort) = abort.as_ref() {
                    abort.withdraw_now();
                }
                return Ok(request("cancel", None));
            }
            if !closed
                && let Some(answer) = started_ask.answer().await
                && answer.subtype == "success"
                && let Some(Value::Object(ref fields)) = answer.response
            {
                if let Some(next) = fields.get("action").and_then(Value::as_str) {
                    next.clone_into(&mut action);
                }
                dialog_content = fields.get("content").cloned();
            }
        }
    }
    let result_input = elicitation_result_input(ElicitationResultHook {
        session_id: &live.id,
        transcript_path: &live.transcript_path,
        cwd: &cwd,
        prompt_id: prompt_id.as_deref(),
        permission_mode: None,
        server_name: server,
        elicitation_id,
        mode,
        action: &action,
        content: dialog_content.as_ref(),
    });
    let runs = host
        .hooks()
        .run_event(HookEvent::ElicitationResult, server, &result_input, &cwd, None)
        .await;
    let mut result_blocked = false;
    for run in runs {
        if run.exit_code == Some(2) || run.blocking_error {
            result_blocked = true;
        }
        if let Some((next_action, next_content)) = run.elicitation_response.clone() {
            action = next_action;
            if let Some(next_content) = next_content {
                dialog_content = Some(next_content);
            }
        }
    }
    if result_blocked {
        return Ok(request("decline", None));
    }
    Ok(request(&action, dialog_content.as_ref()))
}

/// The JSON-RPC frame answering a server-to-client request.
pub(crate) fn server_request_reply(id: &Value, reply: Result<Value, (i64, &str)>) -> Value {
    match reply {
        Ok(result) => json!({"jsonrpc": "2.0", "id": id, "result": result}),
        Err((code, message)) => json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": code, "message": message},
        }),
    }
}

/// Marks an open elicitation on the connection's shared state; dropping it
/// decrements the count and records the close time (the reference's `finally`).
pub(crate) struct ElicitationOpenGuard<'a>(pub(crate) &'a ConnectionActivity);

impl Drop for ElicitationOpenGuard<'_> {
    fn drop(&mut self) {
        self.0.end_elicitation();
    }
}

/// Routes one server notification the way every remote reader does: progress
/// keeps the call's idle watchdog alive, a cancel notification aborts the
/// named pending server request, the elicitation completion is the one the
/// handler needs, and a tools list change asks the host to refetch this
/// server's tools.
pub(crate) fn handle_server_notification(
    host: &Host,
    method: &str,
    params: &Value,
    server: &str,
    activity: &ConnectionActivity,
    tools_changed: Option<&ToolsChanged>,
) {
    if method == "notifications/progress" {
        activity.progress(params);
    } else if method == "notifications/cancelled" {
        cancel_server_request_notification(activity, params);
    } else if method == "notifications/elicitation/complete" {
        elicitation_complete(host, server, params);
    } else if method == "notifications/tools/list_changed"
        && let Some(tools_changed) = tools_changed
    {
        tools_changed.notify(server);
    }
}

/// Answers one `elicitation/create` with the connection's open-elicitation
/// marker set, the shape every transport replies through.
pub(crate) async fn answer_elicitation_request(
    host: &Host,
    server: &str,
    params: &Value,
    id: &Value,
    activity: &ConnectionActivity,
    abort: Option<ElicitationAbort>,
) -> Value {
    activity.begin_elicitation();
    let _open = ElicitationOpenGuard(activity);
    server_request_reply(id, elicitation_reply(host, server, params, abort).await)
}

/// The frame answering one server-to-client request: `elicitation/create`
/// from the hooks, `ping` with an empty result, `roots/list` with the
/// workspace roots, and method-not-found for anything else (all measured
/// 2026-12-01 on 2.1.280). One helper for the stdio reader and the remote
/// stream so the two cannot drift.
pub(crate) async fn answer_server_request(
    host: &Host,
    server: &str,
    method: &str,
    params: &Value,
    id: &Value,
    activity: &ConnectionActivity,
    abort: Option<ElicitationAbort>,
) -> Value {
    if method == "elicitation/create" {
        answer_elicitation_request(host, server, params, id, activity, abort).await
    } else if method == "ping" {
        server_request_reply(id, Ok(json!({})))
    } else if method == "roots/list" {
        server_request_reply(id, Ok(roots_list(host)))
    } else {
        json!({
            "jsonrpc": "2.0",
            "id": id,
            "error": {"code": -32601, "message": "Method not found"},
        })
    }
}

/// Posts one server-request reply over the connection's wire. The reference's
/// `_onrequest` sends without awaiting and routes a failure to its own
/// `onerror` logger; this crate carries no such logger, and an HTTP
/// failure status is still recorded on the connection's `last_status` cell by
/// `RemoteWire::post`. The POST is bounded by the connection budget
/// (`MCP_TIMEOUT`) so a server that accepts the reply POST and never answers
/// cannot park the handler task forever.
pub(crate) async fn post_server_reply(wire: &RemoteWire, reply: Value) {
    let deadline = tokio::time::Instant::now() + connect_budget(&wire.host).duration;
    let _ = wire.post(reply, Some(deadline)).await;
}

/// Answers one server request off the request path and posts the reply back
/// over the remote wire, so a JSON-array body's matching response and the
/// stream's next frame settle while the handler runs (the reference's
/// `_onrequest` schedules the handler with `Promise.resolve().then` and never
/// awaits it). The handler claims its per-request latch synchronously before
/// the spawn: a pre-fired latch withdraws the dialog ask as soon as the
/// handler opens it (the ask is opened then withdrawn through the canceller),
/// and the reply is skipped when the handler latch fired. A modern-era
/// connection drops the request silently - no handler runs and no reply is
/// posted (the reference's `_shouldDropInbound`). The handler task is tracked
/// on the connection's activity so a client drop aborts it. The spawn sits in
/// a synchronous helper so the task's `Send` check does not recurse through
/// the caller's async state machine.
pub(crate) fn spawn_answer_server_request_later(
    host: &Host,
    wire: RemoteWire,
    method: String,
    params: Value,
    id: Value,
) {
    // The modern-era `_shouldDropInbound` drops a server request: no handler
    // runs and no reply POST is sent. A connection already closing spawns
    // nothing either.
    if wire.modern() || wire.activity.is_closed() {
        return;
    }
    let key = response_key(&id);
    let (claim, abort) = claim_server_request(&wire.activity, &method, &key);
    let host = host.clone();
    let activity = std::sync::Arc::clone(&wire.activity);
    let handle = tokio::spawn(async move {
        let reply = answer_server_request(
            &host,
            &wire.server,
            &method,
            &params,
            &id,
            &wire.activity,
            abort,
        )
        .await;
        if !claim.is_aborted() {
            post_server_reply(&wire, reply).await;
        }
    });
    activity.track_task(handle);
}

/// Spawns one server-request handler for a stdio connection: the reader keeps
/// reading while the handler runs, and the reply writes through the shared
/// stdin mutex so it never interleaves with a request line. The handler
/// registers its per-request latch synchronously before the spawn, and the
/// reply is skipped when the handler latch fired. The task is tracked on the
/// connection's activity so a client drop aborts it. The reply write is
/// bounded by the connection budget, and a timed-out or failed reply write
/// tears the shared connection down through `teardown`.
pub(crate) fn spawn_answer_server_request_stdio(
    host: &Host,
    server: String,
    stdin: std::sync::Arc<tokio::sync::Mutex<ChildStdin>>,
    activity: std::sync::Arc<ConnectionActivity>,
    method: String,
    params: Value,
    id: Value,
    teardown: StdioTeardown,
) {
    if activity.is_closed() {
        teardown.tear_down();
        return;
    }
    let key = response_key(&id);
    let (claim, abort) = claim_server_request(&activity, &method, &key);
    let host = host.clone();
    let tracker = std::sync::Arc::clone(&activity);
    let handle = tokio::spawn(async move {
        let reply =
            answer_server_request(&host, &server, &method, &params, &id, &activity, abort).await;
        if !claim.is_aborted() {
            let reply = crate::support::json_text(&reply);
            let deadline = tokio::time::Instant::now() + connect_budget(&host).duration;
            let _ = write_stdin_line(
                &stdin,
                &reply,
                Some(deadline),
                &activity,
                Some(&teardown),
                Some(&claim),
            )
            .await;
        }
    });
    tracker.track_task(handle);
}

/// The additional working directories `roots/list` reports: settings
/// `permissions.additionalDirectories` plus each `--add-dir`, published once
/// at startup as the reference's launch options are.
pub fn set_workspace_roots(host: &Host, dirs: &[PathBuf]) {
    let mut slot = host
        .elicitation_state()
        .workspace_roots
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    *slot = dirs.to_vec();
}

/// `roots/list`'s result (measured 2026-12-01 against 2.1.280): the session's
/// live working directory first, as the OS reports it (canonical on this
/// host), then the additional working directories deduped and sorted by path,
/// each as a `file:` URL. A URI already listed is dropped. A trusted
/// `set_cwd` moves the first root; the process directory stays where it was.
pub fn roots_list(host: &Host) -> Value {
    let cwd = host.session().installed_session_cwd();
    roots_list_for(host, cwd.as_deref())
}

/// `roots_list`'s body for a known working directory, so a test can pass a
/// moved directory without moving the process's. `None` omits the cwd root
/// and keeps relative additional entries as written, as the launch directory
/// could not be read.
pub(crate) fn roots_list_for(host: &Host, cwd: Option<&Path>) -> Value {
    let mut roots: Vec<Value> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    if let Some(cwd) = cwd {
        push_root(&mut roots, &mut seen, cwd);
    }
    // A relative settings entry resolves against the cwd before it is sorted,
    // as the reference's `path.resolve` does.
    let mut additional: Vec<PathBuf> = host
        .elicitation_state()
        .workspace_roots
        .read()
        .map(|slot| slot.clone())
        .unwrap_or_default()
        .into_iter()
        .map(|dir| match cwd {
            Some(cwd) if dir.is_relative() => cwd.join(dir),
            _ => dir,
        })
        .collect();
    additional.sort();
    additional.dedup();
    for dir in &additional {
        push_root(&mut roots, &mut seen, dir);
    }
    json!({"roots": roots})
}

pub(crate) fn push_root(
    roots: &mut Vec<Value>,
    seen: &mut std::collections::HashSet<String>,
    path: &Path,
) {
    let uri = crate::support::file_uri(path);
    if seen.insert(uri.clone()) {
        roots.push(json!({"uri": uri}));
    }
}

/// A server's `notifications/elicitation/complete`: the reference emits its
/// own system row for every one, whether or not a flow is waiting (measured
/// 2026-11-22: the form case carries an id no flow registered). This crate
/// opens no flows because URL mode is refused, so only the row is owed. A
/// completion that beats the first turn's context install is held, not
/// dropped (measured 2026-11-27: an immediate notification after initialize
/// still answers its row).
pub(crate) fn elicitation_complete(host: &Host, server: &str, params: &Value) {
    let state = host.elicitation_state();
    let context = state.context.get();
    let bridge = host.control().control_channel();
    let ready = context.is_some()
        && state.turn_recording.load(std::sync::atomic::Ordering::SeqCst)
        && bridge.is_some();
    if !ready {
        hold_elicitation_complete(host, server, params);
        return;
    }
    let Some(core) = context else {
        return;
    };
    let Some(bridge) = bridge else {
        return;
    };
    let live = context_live_session(core);
    let row = elicitation_complete_row(server, params, live.id.as_str());
    if bridge.emit(&row) {
        // Streamed mid-turn: the turn records the row in the transcript
        // before it closes (the reader thread cannot reach the recorder).
        hold_streamed_elicitation_completion(host, row);
    }
}
