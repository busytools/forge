//! The route handler: hello probe, path parsing, splice, re-header,
//! and the streaming forward.
//!
//! Routing rules, in the order they are checked:
//! - `<segments>/api/hello` answers 404 and never constructs the
//!   upstream leg - the CLI's connectivity probe must not become an
//!   authenticated request to a third party on a path that needs no
//!   auth.
//! - A closed session triple on a `/v1/messages` request answers 410
//!   GONE before any account is selected, forwarding nothing: a release
//!   closes the triple and a respawn closes the id it replaced, and a
//!   fresh registration or respawn for that triple clears the mark.
//! - `<segments>/v1/messages` (query ignored) resolves the binding and
//!   forwards to the bound account's upstream with the real credential
//!   attached and the CLI's dummy stripped. A bound session keeps its
//!   account for its whole life while that account declares the model in
//!   the request body, directly or through an alias: an account the config
//!   removes is retired rather than dropped, and a model the account does
//!   not declare is refused with a 503 naming the account, session and
//!   model, forwarding nothing. An unbound session selects an account now,
//!   from the model in its own body; an unknown org answers 404 and no
//!   eligible or all-cooling walk answers 503, forwarding nothing.
//! - The failing response streams back to the CLI untouched, but the
//!   triggers it carries mark the account exhausted and rotate the
//!   binding, so the CLI's retry lands on the next account with
//!   nothing replayed.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::{Duration, SystemTime};

use bytes::Bytes;
use forge_primitives::account::ProviderRouting;
use futures_util::{Stream, StreamExt};
use hyper::body::Frame;
use hyper::header::{CONTENT_LENGTH, TRANSFER_ENCODING};
use hyper::{HeaderMap, Method, Request, StatusCode};

use crate::account::AccountKey;
use crate::binding::{Bindings, DUMMY_CREDENTIAL, InsertOutcome, credential_variable_for};
use crate::listener::{RouteHandler, StreamBody, text_response};
use crate::rotation::RotationState;
use crate::splice::{splice_model, splice_provider};

/// The upstream an account with no base URL of its own talks to: the
/// four Anthropic accounts declare none today, and the CLI's default
/// host is what they have always used.
const ANTHROPIC_UPSTREAM: &str = "https://api.anthropic.com";

/// How long the upstream may produce nothing at all before the
/// forwarded turn is abandoned. An idle bound, not a deadline for the
/// whole response: a turn streams for as long as the model takes, and
/// only silence means the leg is wedged.
pub const FORWARD_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// How long the connect and the TLS handshake may take before the
/// request is abandoned. Well under the idle bound: a host that
/// blackholes the SYN never reaches the first byte, so the idle bound
/// alone would hold the turn open for it, longer than the kernel's own
/// connect timeout did before the leg carried any bound at all.
pub const FORWARD_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// How long the upstream may take to send its first content byte once
/// the response body starts. Queueing plus prefill on a long context can
/// take minutes at OpenRouter, and the harm this bound prevents is
/// measured in hours, so the grace must exceed a plausible
/// time-to-first-token. [`FORWARD_IDLE_TIMEOUT`] cannot cover this: it
/// is a per-read bound, and every comment byte resets it.
pub const FORWARD_FIRST_CONTENT_TIMEOUT: Duration = Duration::from_secs(300);

/// How long the upstream may go between content bytes once content has
/// started. Comments are keepalives, not content, so a stream that
/// degrades to comment-only is cut rather than held open forever.
pub const FORWARD_CONTENT_IDLE_TIMEOUT: Duration = Duration::from_secs(300);

/// The most a single unbroken SSE line may measure before observation
/// gives up on the stream: a line this long is not a response forge can
/// classify, and its bytes still forward untouched.
const OBSERVED_LINE_LIMIT: usize = 64 * 1024;

/// How long the generation lookup may take. It runs after the turn has
/// completed, so a wedged lookup must not hold its task open.
const GENERATION_LOOKUP_TIMEOUT: Duration = Duration::from_secs(10);

/// The most a generation lookup's body may measure. A router answer is a
/// small JSON object; a body past this is not one, and it must not grow
/// the record task's memory.
const GENERATION_BODY_LIMIT: usize = 64 * 1024;

/// The error type a streamed body yields.
type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// A forwarded body cut because the upstream stopped answering: it sent
/// no content within the first-content bound, or no content for the
/// content-idle bound after content had started. The CLI sees a cut body
/// and its own retry path engages.
#[derive(Debug, thiserror::Error)]
enum ForwardStall {
    #[error(
        "the upstream sent no content within {bound:?} of the body starting; only keepalives arrived"
    )]
    FirstContent { bound: Duration },
    #[error(
        "the upstream sent no content for {bound:?} after content started; only keepalives arrived"
    )]
    ContentIdle { bound: Duration },
}

/// The class of the line a response byte belongs to.
#[derive(Clone, Copy, Debug)]
enum LineClass {
    /// An SSE comment line: it starts with `:` and is a keepalive.
    Comment,
    /// A line carrying real response content.
    Content,
    /// A blank line, which separates events and carries nothing.
    Blank,
}

/// Classifies a response byte stream as content or SSE comment
/// keepalives without touching the bytes.
///
/// A line begins at the start of the stream and after every `\n`, `\r\n`
/// or lone `\r`; a line beginning with `:` is a comment, a blank line is
/// neither, and any other line is content. Partial-line state carries
/// across chunk boundaries.
#[derive(Debug)]
struct ContentTracker {
    /// True when the next byte starts a new line.
    at_line_start: bool,
    /// True when the previous byte was `\r`: the `\n` of a CRLF pair ends
    /// the line the `\r` already ended, so it must not start a blank one.
    after_cr: bool,
    /// The class of the line currently being read.
    current: Option<LineClass>,
    content_bytes: u64,
    keepalive_bytes: u64,
    total_bytes: u64,
}

impl ContentTracker {
    fn new() -> Self {
        Self {
            at_line_start: true,
            after_cr: false,
            current: None,
            content_bytes: 0,
            keepalive_bytes: 0,
            total_bytes: 0,
        }
    }

    /// Fold one chunk in and answer whether it carried any content byte.
    fn observe(&mut self, bytes: &[u8]) -> bool {
        let mut content_in_chunk = false;
        for &byte in bytes {
            self.total_bytes += 1;
            if self.after_cr {
                self.after_cr = false;
                if byte == b'\n' {
                    continue;
                }
            }
            if self.at_line_start {
                self.current = Some(if byte == b'\r' || byte == b'\n' {
                    LineClass::Blank
                } else if byte == b':' {
                    LineClass::Comment
                } else {
                    LineClass::Content
                });
                self.at_line_start = false;
            }
            match self.current {
                Some(LineClass::Content) => {
                    self.content_bytes += 1;
                    content_in_chunk = true;
                }
                Some(LineClass::Comment) => self.keepalive_bytes += 1,
                Some(LineClass::Blank) | None => {}
            }
            if byte == b'\n' || byte == b'\r' {
                self.at_line_start = true;
                self.current = None;
                self.after_cr = byte == b'\r';
            }
        }
        content_in_chunk
    }
}

/// The two bounds a forwarded body is held to.
#[derive(Clone, Copy, Debug)]
struct StallBounds {
    first_content: Duration,
    content_idle: Duration,
}

/// Everything a `gateway_forward_stalled` record needs, owned because
/// the body stream outlives the handler's borrows.
struct StallContext {
    account: String,
    org: String,
    project: String,
    session: String,
    model: String,
    upstream: String,
    status: u16,
    request_id: String,
    send_started: tokio::time::Instant,
}

/// A body stream that cuts itself when the upstream stops answering.
///
/// The socket's per-read bound cannot see this: a comment byte resets
/// it, so an upstream that sends `: OPENROUTER PROCESSING` forever never
/// trips anything. Each poll is raced against the applicable deadline -
/// first content since the body's first poll, then content-to-content
/// once content has started - and crossing it logs once and ends the
/// body with a [`ForwardStall`].
///
/// A body that is not polled across its deadline is not evidence of
/// silence: client backpressure, a sleeping machine or a wedged reader
/// all stop the polls without stopping the upstream. When the gap since
/// the previous poll exceeds the bound, the clock restarts from now so
/// only upstream silence is cut.
struct StalledStream<S> {
    inner: S,
    tracker: ContentTracker,
    bounds: StallBounds,
    context: StallContext,
    first_content_deadline: tokio::time::Instant,
    last_content_at: tokio::time::Instant,
    saw_content: bool,
    deadline: tokio::time::Instant,
    /// The previous poll's instant, or `None` before the first one.
    last_poll_at: Option<tokio::time::Instant>,
    /// Kept across polls so a deadline still wakes the task when the
    /// inner stream is silent and produces nothing to poll on.
    sleep: Pin<Box<tokio::time::Sleep>>,
    done: bool,
}

impl<S> StalledStream<S> {
    fn new(inner: S, bounds: StallBounds, context: StallContext) -> Self {
        let deadline = tokio::time::Instant::now() + bounds.first_content;
        Self {
            inner,
            tracker: ContentTracker::new(),
            bounds,
            context,
            first_content_deadline: deadline,
            last_content_at: deadline,
            saw_content: false,
            deadline,
            last_poll_at: None,
            sleep: Box::pin(tokio::time::sleep_until(deadline)),
            done: false,
        }
    }

    /// The stall record and the body's ending: logged once, then the
    /// stream is finished.
    fn stall_item(&mut self) -> Result<Frame<Bytes>, BoxError> {
        self.done = true;
        let (phase, error) = if self.saw_content {
            ("content-idle", ForwardStall::ContentIdle { bound: self.bounds.content_idle })
        } else {
            ("first-content", ForwardStall::FirstContent { bound: self.bounds.first_content })
        };
        self.emit_stall(phase);
        Err(Box::new(error) as BoxError)
    }

    fn emit_stall(&self, phase: &'static str) {
        let context = &self.context;
        tracing::warn!(
            target: "forge_gateway::forward",
            event_name = "gateway_forward_stalled",
            account = %context.account,
            org = %context.org,
            project = %context.project,
            session = %context.session,
            model = %context.model,
            upstream = %context.upstream,
            request_id = %context.request_id,
            status = context.status,
            phase = phase,
            elapsed_ms = context.send_started.elapsed().as_millis(),
            since_content_ms = self.saw_content.then(|| self.last_content_at.elapsed().as_millis()),
            content_bytes = self.tracker.content_bytes,
            keepalive_bytes = self.tracker.keepalive_bytes,
            bytes_total = self.tracker.total_bytes,
            "the forward's upstream opened the response and stopped sending content; the CLI \
             got a cut response it retries",
        );
    }
}

impl<S> Stream for StalledStream<S>
where
    S: Stream<Item = Result<Frame<Bytes>, BoxError>> + Unpin,
{
    type Item = Result<Frame<Bytes>, BoxError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        let now = tokio::time::Instant::now();
        if this.last_poll_at.is_none() {
            // The first body poll is head arrival: the first-content
            // clock starts here, not at the send.
            this.first_content_deadline = now + this.bounds.first_content;
            this.last_content_at = now;
        } else {
            // **A poll arriving well past its deadline means the body
            // was not serviced when the timer fired**: client
            // backpressure, a sleeping machine, a wedged reader. That is
            // not the upstream going silent, so the clock restarts from
            // this poll. The grace is a tenth of the bound: a scheduler
            // delivering the timer a moment late sits under it, while a
            // reader that stopped pulling the body resumes far later.
            // (Half a bound was tried and cut real pauses as stalls; a
            // gap test with no grace re-armed on the timer's own wake.)
            let bound =
                if this.saw_content { this.bounds.content_idle } else { this.bounds.first_content };
            let late_by = now.saturating_duration_since(if this.saw_content {
                this.last_content_at + this.bounds.content_idle
            } else {
                this.first_content_deadline
            });
            if late_by > bound / 10 {
                if this.saw_content {
                    this.last_content_at = now;
                } else {
                    this.first_content_deadline = now + this.bounds.first_content;
                }
            }
        }
        this.last_poll_at = Some(now);
        let deadline = if this.saw_content {
            this.last_content_at + this.bounds.content_idle
        } else {
            this.first_content_deadline
        };
        if deadline != this.deadline {
            this.deadline = deadline;
            this.sleep.as_mut().reset(deadline);
        }
        // The inner stream is polled first: a chunk that is already
        // ready is the upstream answering, even at the deadline.
        match this.inner.poll_next_unpin(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                let carried_content =
                    frame.data_ref().is_some_and(|data| this.tracker.observe(data));
                if carried_content {
                    this.saw_content = true;
                    this.last_content_at = tokio::time::Instant::now();
                } else if tokio::time::Instant::now() >= deadline {
                    // A flood of comments keeps the inner stream Ready,
                    // so the sleep is never polled; the deadline still
                    // has to cut.
                    return Poll::Ready(Some(this.stall_item()));
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => Poll::Ready(Some(Err(error))),
            Poll::Ready(None) => {
                this.done = true;
                Poll::Ready(None)
            }
            Poll::Pending => match this.sleep.as_mut().poll(cx) {
                Poll::Ready(()) => Poll::Ready(Some(this.stall_item())),
                Poll::Pending => Poll::Pending,
            },
        }
    }
}

/// Whether `haystack` contains `needle` byte for byte. The observer's
/// parse gate: a raw search is far cheaper than a JSON parse.
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|window| window == needle)
}

/// One OpenRouter call's serving facts, fed from the response bytes as
/// they pass through and logged once when the stream ends.
#[derive(Debug, Default)]
struct CallObserver {
    line: Vec<u8>,
    /// True when the previous byte was `\r`: the `\n` of a CRLF pair ends
    /// the line the `\r` already ended, so it must not start a blank one.
    after_cr: bool,
    disabled: bool,
    /// The measured size of the line that crossed the bound, taken by the
    /// stream so the one record about the give-up can name it.
    gave_up: Option<usize>,
    saw_start: bool,
    finished: bool,
    model: Option<String>,
    provider: Option<String>,
    cost: Option<f64>,
}

impl CallObserver {
    /// Fold one pass-through chunk into the SSE line and classify every
    /// completed `data:` line. A line ends at `\n`, `\r\n` or a lone `\r`,
    /// as SSE defines it and as [`ContentTracker`] reads the same bytes.
    /// Bytes are split on those ends with slice copies rather than
    /// byte-by-byte pushes, and the line buffer is handed back after each
    /// line, so a stream of token deltas does not regrow it per line. A
    /// single line past [`OBSERVED_LINE_LIMIT`] disables observation for
    /// the rest of the stream rather than growing the buffer: the bytes
    /// still forward, the record is what is lost.
    fn observe(&mut self, bytes: &[u8]) {
        if self.disabled {
            return;
        }
        let mut rest = bytes;
        loop {
            if self.after_cr {
                // The `\n` of a CRLF pair: the `\r` already ended the
                // line, so a `\n` immediately following it starts no line
                // of its own. Any other byte is content of the next line,
                // which must not be swallowed because a `\n` turns up
                // further along.
                let Some(&first) = rest.first() else {
                    return;
                };
                self.after_cr = false;
                if first == b'\n' {
                    rest = &rest[1..];
                    continue;
                }
            }
            let Some(index) = rest.iter().position(|byte| *byte == b'\n' || *byte == b'\r') else {
                self.append_line(rest);
                return;
            };
            let byte = rest[index];
            self.append_line(&rest[..index]);
            if self.disabled {
                return;
            }
            self.classify_and_clear();
            self.after_cr = byte == b'\r';
            rest = &rest[index + 1..];
            if rest.is_empty() {
                return;
            }
        }
    }

    /// Append pass-through bytes to the current line, disabling observation
    /// once the line crosses the bound and remembering its measured size so
    /// the stream can say why it stopped observing.
    fn append_line(&mut self, bytes: &[u8]) {
        let measured = self.line.len().saturating_add(bytes.len());
        if measured > OBSERVED_LINE_LIMIT {
            if !self.disabled {
                self.disabled = true;
                self.gave_up = Some(measured);
            }
            self.line.clear();
            return;
        }
        self.line.extend_from_slice(bytes);
    }

    /// Classify the completed line and hand its buffer back for reuse.
    fn classify_and_clear(&mut self) {
        let mut line = std::mem::take(&mut self.line);
        self.classify(&line);
        line.clear();
        self.line = line;
    }

    fn classify(&mut self, line: &[u8]) {
        let Some(payload) = line.strip_prefix(b"data:") else { return };
        // Every token's delta rides a `data:` line, so building a JSON
        // tree for each is the observer's whole cost on a long stream.
        // Only the two event types the record reads are parsed at all,
        // gated on a raw byte search first.
        if !contains_bytes(payload, b"message_start") && !contains_bytes(payload, b"message_delta")
        {
            return;
        }
        let Ok(value) = serde_json::from_slice::<serde_json::Value>(payload.trim_ascii()) else {
            return;
        };
        match value.get("type").and_then(|kind| kind.as_str()) {
            Some("message_start") => {
                self.saw_start = true;
                if let Some(message) = value.get("message") {
                    if let Some(model) = message.get("model").and_then(|value| value.as_str()) {
                        self.model = Some(model.to_owned());
                    }
                    if let Some(provider) = message.get("provider").and_then(|value| value.as_str())
                    {
                        self.provider = Some(provider.to_owned());
                    }
                }
            }
            // A delta before the start names no call forge has seen begin.
            Some("message_delta") if self.saw_start => {
                if let Some(cost) = value
                    .get("usage")
                    .and_then(|usage| usage.get("cost"))
                    .and_then(serde_json::Value::as_f64)
                {
                    self.cost = Some(cost);
                }
            }
            _ => {}
        }
    }
}

/// Everything the one `gateway_call_served` record needs, owned because
/// the record is emitted from a task that outlives the stream.
#[derive(Clone)]
struct CallContext {
    client: reqwest::Client,
    upstream: String,
    credential: String,
    account: String,
    org: String,
    project: String,
    session: String,
    requested_model: String,
    generation_id: Option<String>,
    /// How long the one generation lookup may take. The production const
    /// unless a test shortens it through the gateway's testing setter.
    lookup_timeout: Duration,
}

/// The pass-through stream with one OpenRouter call observed on it: every
/// byte forwards unchanged, and the call's serving facts are logged once
/// when the stream ends - cleanly or cut.
struct ObservedStream<S> {
    inner: S,
    observer: CallObserver,
    context: CallContext,
    done: bool,
    /// True once the inner stream answered `Ready(None)`. A stream that
    /// never gets there - an upstream error or a drop mid-body - leaves
    /// the record partial, because the observed facts stop early.
    ended_cleanly: bool,
}

impl<S> ObservedStream<S> {
    fn new(inner: S, context: CallContext) -> Self {
        Self {
            inner,
            observer: CallObserver::default(),
            context,
            done: false,
            ended_cleanly: false,
        }
    }

    /// Hand the call to a task of its own once. A stream whose response
    /// never carried `message_start` is no call forge saw begin, so it
    /// records nothing; and the record's fallback lookup must not hold the
    /// stream's end. Outside a runtime there is no task to hand it to, so
    /// the finish is silent there.
    fn finish(&mut self) {
        if self.observer.finished {
            return;
        }
        self.observer.finished = true;
        if !self.observer.saw_start {
            return;
        }
        let Ok(handle) = tokio::runtime::Handle::try_current() else {
            return;
        };
        let context = self.context.clone();
        let model = self.observer.model.clone();
        let provider = self.observer.provider.clone();
        let cost = self.observer.cost;
        // Any end that is not the inner stream's own `Ready(None)` - a
        // give-up, an upstream cut, or a client drop - leaves the record
        // with only what was observed up to that point, and the record
        // says so.
        let partial = self.observer.disabled || !self.ended_cleanly;
        handle.spawn(record_served_call(context, model, provider, cost, partial));
    }
}

impl<S> Drop for ObservedStream<S> {
    fn drop(&mut self) {
        // A client that disconnects drops the body instead of reading it
        // to its end; the call it saw begin still owes its one record, and
        // the finished flag keeps the drop from double-recording a stream
        // that already ended.
        self.finish();
    }
}

impl<S> Stream for ObservedStream<S>
where
    S: Stream<Item = Result<Frame<Bytes>, BoxError>> + Unpin,
{
    type Item = Result<Frame<Bytes>, BoxError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.as_mut().get_mut();
        if this.done {
            return Poll::Ready(None);
        }
        match this.inner.poll_next_unpin(cx) {
            Poll::Ready(Some(Ok(frame))) => {
                if let Some(data) = frame.data_ref() {
                    this.observer.observe(data);
                    if let Some(line_bytes) = this.observer.gave_up.take() {
                        tracing::debug!(
                            target: "forge_gateway::forward",
                            event_name = "gateway_observe_disabled",
                            account = %this.context.account,
                            org = %this.context.org,
                            project = %this.context.project,
                            session = %this.context.session,
                            model = %this.context.requested_model,
                            line_bytes = line_bytes,
                            "an observed line crossed the bound; the rest of this stream \
                             forwards unobserved; a record, if any, keeps only what was observed",
                        );
                    }
                }
                Poll::Ready(Some(Ok(frame)))
            }
            Poll::Ready(Some(Err(error))) => {
                this.done = true;
                this.finish();
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                this.done = true;
                this.ended_cleanly = true;
                this.finish();
                Poll::Ready(None)
            }
            Poll::Pending => Poll::Pending,
        }
    }
}

/// The generation lookup's mapped body: the top-level `data` object.
struct GenerationData {
    provider_name: Option<String>,
    model: Option<String>,
    total_cost: Option<f64>,
    usage: Option<f64>,
}

/// The one `gateway_call_served` record, emitted from its own task after
/// the stream ended. When the stream named no provider and the response
/// carried a `gen-` identifier, one generation lookup fills the serving
/// host; it fills the model and the cost too, but only where the stream
/// carried neither - the stream's own values win.
///
/// The record names the lookup's outcome: `generation_id` is the id the
/// response carried (or `-` when it carried none), and `lookup` is
/// `filled` when the GET answered, `failed` when it was attempted and
/// failed, `skipped-provider-known` when the stream already named the
/// provider, and `skipped-no-id` when the response carried no qualifying
/// id. A failed lookup also logs its error on its own event, so a missing
/// host is not mistaken for a call that never knew one. `partial` is true
/// when the stream did not reach its end on the observed path - observation
/// gave up, the upstream cut the body, or the client dropped it - so the
/// record keeps only the facts observed up to that point.
async fn record_served_call(
    context: CallContext,
    model: Option<String>,
    provider: Option<String>,
    cost: Option<f64>,
    partial: bool,
) {
    let mut model = model;
    let mut provider = provider;
    let mut cost = cost;
    let lookup = if provider.is_some() {
        "skipped-provider-known"
    } else if let Some(id) = context.generation_id.as_deref() {
        match fetch_generation(&context, id).await {
            Ok(data) => {
                if provider.is_none() {
                    provider = data.provider_name;
                }
                if model.is_none() {
                    model = data.model;
                }
                if cost.is_none() {
                    cost = data.total_cost.or(data.usage);
                }
                "filled"
            }
            Err(error) => {
                tracing::debug!(
                    target: "forge_gateway::forward",
                    event_name = "gateway_generation_lookup_failed",
                    generation_id = %id,
                    error = %error,
                    "the generation lookup failed; the call record keeps what the stream carried",
                );
                "failed"
            }
        }
    } else {
        "skipped-no-id"
    };
    emit_served_record(
        &context,
        model.as_deref(),
        provider.as_deref(),
        cost,
        lookup,
        context.generation_id.as_deref().unwrap_or("-"),
        partial,
    );
}

/// The one `gateway_call_served` record: the whole fixed field set, emitted
/// synchronously so the stream path and a caller proving the record lands
/// under a directive set drive the same site.
fn emit_served_record(
    context: &CallContext,
    model: Option<&str>,
    provider: Option<&str>,
    cost: Option<f64>,
    lookup: &'static str,
    generation_id: &str,
    partial: bool,
) {
    let served_model = model.unwrap_or("-");
    let provider = provider.unwrap_or("-");
    tracing::debug!(
        target: "forge_gateway::forward",
        event_name = "gateway_call_served",
        account = %context.account,
        org = %context.org,
        project = %context.project,
        session = %context.session,
        requested_model = %context.requested_model,
        served_model = %served_model,
        provider = %provider,
        cost = ?cost,
        generation_id = %generation_id,
        lookup = lookup,
        partial = partial,
        "the OpenRouter call completed; the serving host, model and cost are its post-hoc record",
    );
}

/// Emit one `gateway_call_served` record through the production site, for
/// a caller proving the record lands under a set of log directives. The
/// context names its provider, so no fallback lookup runs.
#[cfg(any(test, feature = "testing"))]
pub fn emit_a_gateway_call_served_for_test() {
    let context = CallContext {
        client: reqwest::Client::new(),
        upstream: "https://openrouter.ai/api".to_owned(),
        credential: String::new(),
        account: "OpenRouter".to_owned(),
        org: "Busytools".to_owned(),
        project: "forge".to_owned(),
        session: "session-1".to_owned(),
        requested_model: "deepseek-v4.1-flash".to_owned(),
        generation_id: None,
        lookup_timeout: GENERATION_LOOKUP_TIMEOUT,
    };
    emit_served_record(
        &context,
        Some("deepseek/deepseek-v4.1-flash-1017"),
        Some("Baidu"),
        Some(0.000_004_631_4),
        "skipped-provider-known",
        "-",
        false,
    );
}

/// One `GET {upstream}/v1/generation?id=<id>` for a completed call's
/// serving host and cost. Tolerant by design: an absent field leaves the
/// stream's own value in place, and any failure answers the reason rather
/// than failing a turn that already completed - the record names it on
/// its own event.
async fn fetch_generation(context: &CallContext, id: &str) -> Result<GenerationData, String> {
    let url = format!("{}/v1/generation?id={id}", context.upstream);
    let credential = &context.credential;
    let response = context
        .client
        .get(url.as_str())
        .header(hyper::header::AUTHORIZATION, format!("Bearer {credential}"))
        .timeout(context.lookup_timeout)
        .send()
        .await
        .map_err(|error| format!("GET {url} failed: {error}"))?;
    let status = response.status();
    if !status.is_success() {
        return Err(format!("GET {url} answered {status}"));
    }
    if response.content_length().is_some_and(|length| length > GENERATION_BODY_LIMIT as u64) {
        return Err(format!("GET {url} declared a body over {GENERATION_BODY_LIMIT} bytes"));
    }
    let mut body = Vec::new();
    let mut chunks = response.bytes_stream();
    while let Some(chunk) = chunks.next().await {
        let chunk = chunk.map_err(|error| format!("GET {url} body failed: {error}"))?;
        if body.len().saturating_add(chunk.len()) > GENERATION_BODY_LIMIT {
            return Err(format!("GET {url} answered a body over {GENERATION_BODY_LIMIT} bytes"));
        }
        body.extend_from_slice(&chunk);
    }
    let body: serde_json::Value = serde_json::from_slice(&body)
        .map_err(|error| format!("GET {url} answered a body that does not parse: {error}"))?;
    let data = body.get("data").ok_or_else(|| format!("GET {url} answered no top-level data"))?;
    Ok(GenerationData {
        provider_name: data
            .get("provider_name")
            .and_then(|value| value.as_str())
            .map(str::to_owned),
        model: data.get("model").and_then(|value| value.as_str()).map(str::to_owned),
        total_cost: data.get("total_cost").and_then(serde_json::Value::as_f64),
        usage: data.get("usage").and_then(serde_json::Value::as_f64),
    })
}

/// Why a request could not be bound to an account.
#[derive(Debug)]
pub enum SelectFailure {
    /// The org in the path is not in the config.
    UnknownOrg { org: String },
    /// No account in the walk declares the model.
    NoEligibleAccount { model: String, org: String },
    /// The whole walk is inside a rotation cooldown: they serve the
    /// model, they are cooling until `reset_in`.
    BudgetExhausted { tried: usize, org: String, model: String, reset_in: Duration },
}

/// Why the forward's select-and-bind step produced no account: either
/// selection failed or the session triple the bind would use is closed.
#[derive(Debug)]
enum RouteSelectionFailure {
    Select(SelectFailure),
    Closed { org: String, project: String, session: String },
}

/// The account a route settles on for a session and whether the route
/// itself inserted the binding: a freshly bound account is cleared when a
/// config reload drops its model declaration; a pre-existing binding is
/// left where it was.
#[derive(Debug)]
struct RouteBinding {
    account: AccountKey,
    freshly_bound: bool,
}

/// What a `/model` switch did to a session's gateway binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelRebind {
    /// The bound account already declares the requested model.
    Kept,
    /// The binding moved from the bound account to a declaring one.
    Rebound { from: AccountKey, to: AccountKey },
    /// The session's open segment was unbound; the switch bound it to an
    /// account declaring the requested model.
    Bound { to: AccountKey },
    /// No account in the org declares the requested model; the binding is
    /// left as it was, unbound or on its current account.
    NoDeclarer,
    /// The session's segment is closed, so the binding could not move.
    Closed,
    /// Concurrent writers kept moving the binding across every attempt;
    /// the switch neither moved nor recorded a rollback. The segment is
    /// open, not closed.
    Contended,
}

/// What a failed `/model` switch rolled its segment's binding back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ModelRollback {
    /// The binding moved back from the rebound account to the account it
    /// moved off.
    Restored { from: AccountKey, to: AccountKey },
    /// The switch had bound an unbound segment; the rollback unbinds it
    /// again, leaving the segment open and unbound.
    Unbound { from: AccountKey },
}

/// The most pending `/model` rollback records one segment may hold. The
/// close/respawn cleanup is the primary bound; this defensive cap evicts
/// the oldest record so a segment whose switches are never answered cannot
/// grow its stack without limit.
const MAX_PENDING_MODEL_REBINDS_PER_SEGMENT: usize = 8;

/// The most segments that may hold pending `/model` rollback records and
/// the most records across all of them. Cleanup on close and respawn is
/// the primary bound; these defensive caps evict the oldest entries so a
/// long-running server stays bounded even if cleanup never runs.
const MAX_PENDING_MODEL_REBIND_SEGMENTS: usize = 256;
const MAX_PENDING_MODEL_REBIND_RECORDS: usize = 1024;

/// How many times a rebind re-reads the binding when `replace_if`
/// refuses because a concurrent route, rotation or respawn moved it. The
/// loop is bounded so a triple that keeps moving cannot spin.
const REBIND_CAS_ATTEMPTS: usize = 4;

/// The most per-session forward clients the map may hold. Close, unbind
/// and respawn forget a session's client, so this is the defensive bound
/// against a cleanup path that misses or an entry for a triple unbound
/// outside a release, and a long-running server must stay bounded even
/// when cleanup misses. Releases mark or remove the binding before the
/// forget under the same map lock, so a released triple's client is not
/// cached.
const MAX_SESSION_CLIENTS: usize = 512;

/// The account a pending `/model` switch moved a session off, kept until
/// the CLI answers the switch so a failed model restores the previous
/// binding. `previous` is `None` when the switch bound an open unbound
/// segment, so the rollback unbinds it again.
#[derive(Debug, Clone, PartialEq, Eq)]
struct PendingModelRebind {
    model: String,
    /// The account the switch moved off, or `None` when the segment was
    /// unbound and the switch bound it from scratch.
    previous: Option<AccountKey>,
    rebound_to: AccountKey,
    /// Push order, so the defensive global cap evicts the oldest record.
    /// Rollback order comes from the stack itself, oldest first.
    sequence: u64,
}

/// The gateway's route handler: bindings + the account pool +
/// rotation state + the upstream client.
pub struct Gateway {
    pub bindings: Bindings,
    pool: Arc<crate::AccountPool>,
    client: reqwest::Client,
    /// One forward client per session triple when `session_client_host`
    /// is installed, so sessions do not share one HTTP/2 connection and
    /// queue their multi-MB uploads behind each other. Lock order: this
    /// may be taken under `model_switch_lock` or the workspace pool
    /// lock, and while it is held the code reads `bindings`; no path
    /// takes this lock while the bindings lock is held (bindings methods
    /// release it before returning).
    session_clients: parking_lot::Mutex<HashMap<(String, String, String), reqwest::Client>>,
    /// The host port that builds a session's client on first use. `None`
    /// keeps every forward on the shared `client`, as before.
    session_client_host: Option<Arc<dyn crate::ProviderHost>>,
    /// Pending `/model` rebinds, keyed by the session's binding triple:
    /// each segment's switch history, oldest first. A switch the binding
    /// already serves drops records for other models and keeps same-model
    /// records, so a duplicate submit never drops the rollback a failure
    /// still owes; a failed tail restores its previous account, and a
    /// failed entry with a newer switch in flight hands its previous
    /// account to that newer entry.
    pending_model_rebinds:
        parking_lot::Mutex<HashMap<(String, String, String), Vec<PendingModelRebind>>>,
    /// Monotonic stamp for each pending `/model` rollback record, so the
    /// defensive global cap can evict the oldest entry across segments.
    pending_model_rebind_sequence: std::sync::atomic::AtomicU64,
    /// Serializes `/model` rebind, rollback and pending cleanup on the
    /// gateway. Lock order: this, then `rotation`, then `bindings`, with
    /// `pending_model_rebinds` taken inside it.
    model_switch_lock: parking_lot::Mutex<()>,
    /// Each org's walk order, from the config the caller loaded. Read
    /// when a session has no binding and selection must run.
    org_pins: parking_lot::Mutex<HashMap<String, crate::selection::OrgPin>>,
    /// Per-model OpenRouter provider-routing blocks, keyed by their
    /// `[models]` table name. A forward to an OpenRouter account reads a
    /// block by the request body's spelling first, then by the account's
    /// declared name that spelling resolves to, so no project pin is
    /// needed. Replaced on boot and on every config reload.
    provider_routing:
        parking_lot::Mutex<HashMap<String, forge_primitives::account::ProviderRouting>>,
    /// Exhaustion marks and cooldowns, shared with the workspace's
    /// `rate_limit_event` reports. The numbers inside arrive from
    /// `[gateway]` at boot and again on a config reload; the cooldown and
    /// streak maps are the running state and are not replaced by a reload
    /// that leaves the numbers alone.
    rotation: parking_lot::Mutex<RotationState>,
    /// Bumped by every cooldown write that can change what [`Self::select_for`]
    /// answers, so a reader outside this crate can announce the change
    /// instead of holding a roster snapshot the clock has moved past.
    rotation_generation: tokio::sync::watch::Sender<u64>,
    /// How long a response may go without its first content byte.
    first_content_timeout: Duration,
    /// How long content may stop once it has started.
    content_idle_timeout: Duration,
    /// How long the one generation lookup may take. The const in
    /// production; a test shortens it through the testing setter so a
    /// silent endpoint is reachable within one.
    generation_lookup_timeout: parking_lot::Mutex<Duration>,
    /// Test-only seam called inside `rebind_session_for_model` between
    /// reading the live binding and its compare-and-swap, so a test can
    /// move the binding under every attempt deterministically.
    #[cfg(any(test, feature = "testing"))]
    rebind_attempt_hook: parking_lot::Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Gateway {
    /// The caller builds `client` through `ProviderHost`, so the
    /// forward leg carries the TLS trust and the bounds every other
    /// outbound path does:
    /// `host.streaming_http_client(FORWARD_CONNECT_TIMEOUT, FORWARD_IDLE_TIMEOUT)`.
    pub fn new(pool: Arc<crate::AccountPool>, client: reqwest::Client) -> Self {
        Self::with_stall_bounds(
            pool,
            client,
            FORWARD_FIRST_CONTENT_TIMEOUT,
            FORWARD_CONTENT_IDLE_TIMEOUT,
        )
    }

    /// The stall bounds are consts in production; a test drives them
    /// short through this so a stalled upstream is reachable inside one.
    fn with_stall_bounds(
        pool: Arc<crate::AccountPool>,
        client: reqwest::Client,
        first_content_timeout: Duration,
        content_idle_timeout: Duration,
    ) -> Self {
        Self {
            bindings: Bindings::default(),
            pool,
            client,
            session_clients: parking_lot::Mutex::new(HashMap::new()),
            session_client_host: None,
            pending_model_rebinds: parking_lot::Mutex::new(HashMap::new()),
            pending_model_rebind_sequence: std::sync::atomic::AtomicU64::new(0),
            model_switch_lock: parking_lot::Mutex::new(()),
            org_pins: parking_lot::Mutex::new(HashMap::new()),
            provider_routing: parking_lot::Mutex::new(HashMap::new()),
            rotation: parking_lot::Mutex::new(RotationState::new()),
            rotation_generation: tokio::sync::watch::channel(0).0,
            first_content_timeout,
            content_idle_timeout,
            generation_lookup_timeout: parking_lot::Mutex::new(GENERATION_LOOKUP_TIMEOUT),
            #[cfg(any(test, feature = "testing"))]
            rebind_attempt_hook: parking_lot::Mutex::new(None),
        }
    }

    /// Install the host port that builds one forward client per session.
    /// Without it every forward uses the shared client given to `new`.
    pub fn with_session_clients(mut self, host: Arc<dyn crate::ProviderHost>) -> Self {
        self.session_client_host = Some(host);
        self
    }

    /// Whether the per-session forward client host is installed. Test
    /// visibility only.
    #[cfg(any(test, feature = "testing"))]
    pub fn has_session_client_host_for_test(&self) -> bool {
        self.session_client_host.is_some()
    }

    /// The forward client for `(org, project, session)`: the session's
    /// own client when a host is installed, built on first use and reused
    /// after; the shared client when no host is installed. The build runs
    /// on a blocking worker and the map lock is never held across it:
    /// concurrent first requests may build twice and one is stored while
    /// the other is dropped.
    async fn client_for_session(
        &self,
        org: &str,
        project: &str,
        session: &str,
    ) -> Result<reqwest::Client, String> {
        let Some(host) = self.session_client_host.as_ref() else {
            return Ok(self.client.clone());
        };
        let key = (org.to_owned(), project.to_owned(), session.to_owned());
        let cached = self.session_clients.lock().get(&key).cloned();
        if let Some(client) = cached {
            return Ok(client);
        }
        let host = Arc::clone(host);
        let built = tokio::task::spawn_blocking(move || {
            host.streaming_http_client(FORWARD_CONNECT_TIMEOUT, FORWARD_IDLE_TIMEOUT)
        })
        .await
        .map_err(|error| format!("the session client build task failed: {error}"))?;
        let client = built?;
        // The release check sits inside the map lock: a release removes
        // the binding or sets the closed mark before it forgets the
        // client under this same lock, so holding it makes that ordering
        // conclusive - either this check sees the release, or the
        // release's forget removes the insert that follows.
        let mut clients = self.session_clients.lock();
        if self.bindings.is_closed(org, project, session)
            || self.bindings.binding_for(org, project, session).is_none()
        {
            return Ok(client);
        }
        if !clients.contains_key(&key) && clients.len() >= MAX_SESSION_CLIENTS {
            // At the cap, evict one arbitrary entry: cleanup is the
            // primary bound and the cap only keeps a missed cleanup from
            // growing the map without limit.
            if let Some(victim) = clients.keys().next().cloned() {
                clients.remove(&victim);
                tracing::debug!(
                    target: "forge_gateway::forward",
                    event_name = "gateway_forward_client_evicted",
                    org = %victim.0,
                    project = %victim.1,
                    session = %victim.2,
                    limit = MAX_SESSION_CLIENTS,
                    "the session client map is at its cap; evicted one entry",
                );
            }
        }
        let stored = clients.entry(key).or_insert_with(|| client.clone());
        Ok(stored.clone())
    }

    /// Drop a session's forward client, so its next request builds a
    /// fresh one through the host. Called when the session closes,
    /// unbinds on a failed launch, or is replaced by a respawn.
    pub fn forget_session_client(&self, org: &str, project: &str, session: &str) {
        self.session_clients.lock().remove(&(
            org.to_owned(),
            project.to_owned(),
            session.to_owned(),
        ));
    }

    /// Close a session's binding and forget everything keyed on it: the
    /// closed tombstone that stops a late request from re-binding it, its
    /// pending `/model` rollback records and its forward client. One call
    /// so a release cannot drop only one of the three.
    pub fn close_session(&self, org: &str, project: &str, session: &str) {
        self.bindings.close(org, project, session);
        self.clear_pending_model_rebind(org, project, session);
        self.forget_session_client(org, project, session);
    }

    /// Drop a session's binding without closing the triple, along with
    /// its pending `/model` rollback records and its forward client: the
    /// failed-launch revert keeps an open triple open so the next spawn
    /// can bind it. One call so the revert cannot drop only one of the
    /// three.
    pub fn unbind_session(&self, org: &str, project: &str, session: &str) {
        self.bindings.unbind(org, project, session);
        self.clear_pending_model_rebind(org, project, session);
        self.forget_session_client(org, project, session);
    }

    /// Insert a placeholder forward client for the session triple, so a
    /// test can observe that a release forgets it. Test visibility only.
    #[cfg(any(test, feature = "testing"))]
    pub fn seed_session_client_for_test(&self, org: &str, project: &str, session: &str) {
        self.session_clients.lock().insert(
            (org.to_owned(), project.to_owned(), session.to_owned()),
            reqwest::Client::new(),
        );
    }

    /// Whether the session client map holds an entry for the triple.
    /// Test visibility only.
    #[cfg(any(test, feature = "testing"))]
    pub fn has_session_client_for_test(&self, org: &str, project: &str, session: &str) -> bool {
        self.session_clients.lock().contains_key(&(
            org.to_owned(),
            project.to_owned(),
            session.to_owned(),
        ))
    }

    /// Shorten the generation lookup's bound for a test, so a silent
    /// generation endpoint is reachable inside one rather than after the
    /// production ten seconds. Test visibility only.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_generation_lookup_timeout_for_test(&self, timeout: Duration) {
        *self.generation_lookup_timeout.lock() = timeout;
    }

    /// Install a hook that runs before each `rebind_session_for_model`
    /// compare-and-swap, so a test can drive contention deterministically.
    #[cfg(any(test, feature = "testing"))]
    pub fn set_rebind_attempt_hook_for_test(&self, hook: impl Fn() + Send + Sync + 'static) {
        *self.rebind_attempt_hook.lock() = Some(Arc::new(hook));
    }

    /// Subscribe to the rotation's write notifications: every cooldown that
    /// starts (or is replaced) bumps the generation, so a reader wakes and
    /// re-reads what selection would answer.
    pub fn rotation_watch(&self) -> tokio::sync::watch::Receiver<u64> {
        self.rotation_generation.subscribe()
    }

    /// The soonest live cooldown's end, or `None` when nothing is cooling.
    /// A reader sleeps until it to announce the thaw, which the gateway
    /// cannot publish - the clock drives it, not a write.
    pub fn soonest_cooldown_end(&self, now: SystemTime) -> Option<SystemTime> {
        self.rotation.lock().soonest_cooldown_end(now)
    }

    fn note_rotation_changed(&self) {
        self.rotation_generation.send_modify(|generation| *generation += 1);
    }

    /// The rotation numbers from `[gateway]`: the 429 streak count and
    /// window, and the cooldown when no reset time is known. Called at
    /// boot and again by a config reload that moved them.
    pub fn set_rotation_numbers(&self, numbers: crate::rotation::RotationNumbers) {
        *self.rotation.lock() = RotationState::with_numbers(numbers);
        self.note_rotation_changed();
    }

    /// Publish each org's walk order (primary pin then fallbacks).
    /// Called at construction and again by a config reload.
    pub fn set_org_pins(&self, pins: impl IntoIterator<Item = (String, crate::selection::OrgPin)>) {
        *self.org_pins.lock() = pins.into_iter().collect();
    }

    /// Publish the per-model provider-routing blocks. Called at boot and
    /// again by a config reload.
    pub fn set_provider_routing(
        &self,
        routing: HashMap<String, forge_primitives::account::ProviderRouting>,
    ) {
        *self.provider_routing.lock() = routing;
    }

    /// The published routing map, for a caller proving boot and a reload
    /// hand it over. Test visibility only.
    #[cfg(any(test, feature = "testing"))]
    pub fn provider_map_for_test(
        &self,
    ) -> HashMap<String, forge_primitives::account::ProviderRouting> {
        self.provider_routing.lock().clone()
    }

    /// The block a forward to `account` sends for `model`: looked up by
    /// the request body's own spelling first, then by the declared name
    /// that spelling resolves to (an alias resolves to its model). `None`
    /// when the account does not declare the model, nothing is configured
    /// for it, or the block is empty. The declared-model gate runs before
    /// the lookup, so a block keyed by a spelling the account does not
    /// serve never reaches the body.
    fn model_routing_for(&self, account: &AccountKey, model: &str) -> Option<ProviderRouting> {
        if !self.pool.declares(account, model) {
            return None;
        }
        let direct = self.provider_routing.lock().get(model).cloned();
        let block = if let Some(block) = direct {
            block
        } else {
            let canonical = self.pool.canonical_model_for(account, model)?;
            self.provider_routing.lock().get(&canonical).cloned()?
        };
        (!block.is_empty()).then_some(block)
    }

    /// Which account serves `model` for `org`: the org pin lookup, the
    /// cooling filter and the declared-model walk, WITHOUT binding.
    /// This is the one selection decision - the forward binds what it
    /// returns, and a spawn or the launchpad reads it as the answer.
    pub fn select_for(&self, org: &str, model: &str) -> Result<AccountKey, SelectFailure> {
        self.walk(org, model)
    }

    /// The account a spawn lands on first once the walk thaws: among the
    /// cooling accounts declaring `model`, the one whose cooldown ends
    /// soonest. That is the walk's answer at the first moment any of them
    /// is free, which pin order alone does not give - a later-pinned
    /// account can thaw first.
    ///
    /// A prediction made while the walk refuses, not a selection: an
    /// account still `Loading` when the cooldown lifts is skipped by the
    /// walk, so the read can name one that has not settled. A caller uses
    /// it only where `select_for` fails; the walk's own answer replaces it
    /// as soon as the walk succeeds. Selection never calls it.
    pub fn cooling_account_serving(&self, org: &str, model: &str) -> Option<AccountKey> {
        let pin = self.org_pins.lock().get(org).cloned()?;
        let now = SystemTime::now();
        let rotation = self.rotation.lock();
        pin.accounts
            .iter()
            .chain(pin.fallback_accounts.iter())
            .filter_map(|name| {
                let key = AccountKey(name.clone());
                if !self.pool.declares_selectable(&key, model)
                    || !rotation.is_cooling_down(&key, now)
                {
                    return None;
                }
                Some((key.clone(), rotation.cooldown_end(&key)?))
            })
            // Ties keep pin order: `min_by_key` returns the first minimum.
            .min_by_key(|(_, until)| *until)
            .map(|(key, _)| key)
    }

    fn walk(&self, org: &str, model: &str) -> Result<AccountKey, SelectFailure> {
        let Some(pin) = self.org_pins.lock().get(org).cloned() else {
            return Err(SelectFailure::UnknownOrg { org: org.to_owned() });
        };
        let now = SystemTime::now();
        let rotation = self.rotation.lock();
        let cooling = |name: &String| rotation.is_cooling_down(&AccountKey(name.clone()), now);
        let cooled: Vec<String> = pin
            .accounts
            .iter()
            .chain(pin.fallback_accounts.iter())
            .filter(|n| cooling(n))
            .cloned()
            .collect();
        let pin = crate::selection::OrgPin {
            accounts: pin.accounts.into_iter().filter(|name| !cooling(name)).collect(),
            fallback_accounts: pin
                .fallback_accounts
                .into_iter()
                .filter(|name| !cooling(name))
                .collect(),
        };
        match self.pool.select_account(&pin, org, model) {
            Ok(account) => Ok(account),
            // The walk emptied. When cooling accounts were filtered out,
            // the real cause is exhaustion: they DO serve the model,
            // they are cooling until a knowable time, and the budget
            // failure carries the soonest of THEIR resets. Another org's
            // account clearing sooner is not a time this walk recovers
            // at. A walk empty without cooling is a declared-model miss.
            Err(crate::selection::SelectionError::NoEligibleAccount { model, org }) => {
                let cooled: Vec<AccountKey> = cooled.into_iter().map(AccountKey).collect();
                if let Some(reset) = rotation.soonest_reset_among(&cooled, now) {
                    return Err(SelectFailure::BudgetExhausted {
                        tried: cooled.len(),
                        org,
                        model,
                        reset_in: reset.duration_since(now).unwrap_or(Duration::ZERO),
                    });
                }
                Err(SelectFailure::NoEligibleAccount { model, org })
            }
        }
    }

    /// Move a session's gateway binding onto an account that declares
    /// `model` when the bound account does not. A `/model` switch must
    /// move the binding, since the forward gate refuses a bound account
    /// that does not declare the request's model: without the rebind the
    /// CLI's validation request and every later turn would hit a retrying
    /// 503 until the switch was reverted or the seat respawned. An open
    /// segment with no binding is bound to a declarer at switch time and
    /// records a rollback that unbinds it again; a bound account that
    /// already declares the model leaves the binding where it is
    /// (`Kept`).
    ///
    /// The target is what selection would pick (ready, non-cooling, pin
    /// order); when selection finds none, the soonest-thaw cooling account
    /// declaring the model; when that is absent too, the first account in
    /// the org's walk declaring it, so a Loading or Bailed declarer still
    /// takes the switch. `NoDeclarer` leaves the binding where it was
    /// (unbound or on the current account); a closed segment returns
    /// `Closed`; concurrent writers that keep moving the binding across
    /// every attempt return `Contended`, which binds and records nothing.
    pub fn rebind_session_for_model(
        &self,
        org: &str,
        project: &str,
        session: &str,
        model: &str,
    ) -> ModelRebind {
        let _switch = self.model_switch_lock.lock();
        let key = (org.to_owned(), project.to_owned(), session.to_owned());
        for _ in 0..REBIND_CAS_ATTEMPTS {
            let Some(bound) = self.bindings.binding_for(org, project, session) else {
                if self.bindings.is_closed(org, project, session) {
                    return ModelRebind::Closed;
                }
                let Some(target) = self.rebind_target(org, model) else {
                    return ModelRebind::NoDeclarer;
                };
                match self.bindings.insert_if_absent(org, project, session, target.clone()) {
                    InsertOutcome::Inserted => {
                        self.push_pending_model_rebind(key.clone(), model, None, target.clone());
                        return ModelRebind::Bound { to: target };
                    }
                    InsertOutcome::Closed => return ModelRebind::Closed,
                    // A concurrent writer bound the segment between the
                    // read and the insert; re-read and decide against it.
                    InsertOutcome::Occupied(_) => continue,
                }
            };
            if self.pool.declares(&bound, model) {
                // A switch the binding already serves supersedes pending
                // records for other models, but a same-model duplicate submit
                // must keep the rollback an earlier rebind still owes.
                let mut pending = self.pending_model_rebinds.lock();
                if let Some(stack) = pending.get_mut(&key) {
                    stack.retain(|record| record.model == model);
                    if stack.is_empty() {
                        pending.remove(&key);
                    }
                }
                return ModelRebind::Kept;
            }
            let Some(target) = self.rebind_target(org, model) else {
                return ModelRebind::NoDeclarer;
            };
            // Bind only while the live binding still names `bound`, so a
            // route or rotation bind that moved it in between is never
            // clobbered; a moved binding is re-read and re-evaluated.
            #[cfg(any(test, feature = "testing"))]
            {
                let hook = self.rebind_attempt_hook.lock().clone();
                if let Some(hook) = hook {
                    hook();
                }
            }
            if self.bindings.replace_if(org, project, session, &bound, target.clone()) {
                self.push_pending_model_rebind(
                    key.clone(),
                    model,
                    Some(bound.clone()),
                    target.clone(),
                );
                return ModelRebind::Rebound { from: bound, to: target };
            }
            if self.bindings.is_closed(org, project, session) {
                return ModelRebind::Closed;
            }
        }
        ModelRebind::Contended
    }

    /// The account a `/model` switch should bind to serve `model`: what
    /// selection would pick (ready, non-cooling, pin order); then the
    /// soonest-thaw cooling declarer; then the first declarer in the org's
    /// walk, so a Loading or Bailed declarer still takes the switch.
    /// `None` when no account in the org declares the model.
    fn rebind_target(&self, org: &str, model: &str) -> Option<AccountKey> {
        self.select_for(org, model)
            .ok()
            .or_else(|| self.cooling_account_serving(org, model))
            .or_else(|| self.first_declaring_account(org, model))
    }

    /// Record a pending `/model` rollback for the segment triple, keeping
    /// the per-segment and global defensive caps. `previous` is `None` when
    /// the switch bound an unbound segment, so the rollback unbinds it.
    fn push_pending_model_rebind(
        &self,
        key: (String, String, String),
        model: &str,
        previous: Option<AccountKey>,
        rebound_to: AccountKey,
    ) {
        let sequence =
            self.pending_model_rebind_sequence.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let mut pending = self.pending_model_rebinds.lock();
        let stack = pending.entry(key).or_default();
        stack.push(PendingModelRebind { model: model.to_owned(), previous, rebound_to, sequence });
        if stack.len() > MAX_PENDING_MODEL_REBINDS_PER_SEGMENT {
            stack.remove(0);
        }
        while pending.len() > MAX_PENDING_MODEL_REBIND_SEGMENTS
            || pending.values().map(Vec::len).sum::<usize>() > MAX_PENDING_MODEL_REBIND_RECORDS
        {
            let oldest = pending
                .iter()
                .filter_map(|(segment, records)| {
                    records.first().map(|record| (segment.clone(), record.sequence))
                })
                .min_by_key(|(_, sequence)| *sequence);
            let Some((segment, _)) = oldest else {
                break;
            };
            let Some(records) = pending.get_mut(&segment) else {
                break;
            };
            records.remove(0);
            let empty = records.is_empty();
            if empty {
                pending.remove(&segment);
            }
        }
    }

    /// Forget every pending `/model` rollback record for the segment
    /// triple: its occupant or id is gone, so a late failure must not
    /// match a later occupant. Serialized with rebind and rollback.
    pub fn clear_pending_model_rebind(&self, org: &str, project: &str, session: &str) {
        let _switch = self.model_switch_lock.lock();
        self.clear_pending_model_rebind_locked(org, project, session);
    }

    fn clear_pending_model_rebind_locked(&self, org: &str, project: &str, session: &str) {
        self.pending_model_rebinds.lock().remove(&(
            org.to_owned(),
            project.to_owned(),
            session.to_owned(),
        ));
    }

    /// Roll back a pending `/model` rebind when the CLI refuses `model`.
    ///
    /// The segment's stack holds its switches oldest first. The newest
    /// record naming `model` is the failed switch: when a newer switch is
    /// still in flight its `previous` account is handed to that newer
    /// record and the binding keeps serving it; otherwise the failed
    /// record restores its `previous` account only while the live binding
    /// still names the account it moved to, or unbinds the segment when it
    /// was bound from unbound. Returns what the rollback did when it
    /// happened, `None` when it could not or a newer switch kept the
    /// binding.
    pub fn rollback_model_rebind(
        &self,
        org: &str,
        project: &str,
        session: &str,
        model: &str,
    ) -> Option<ModelRollback> {
        let _switch = self.model_switch_lock.lock();
        let key = (org.to_owned(), project.to_owned(), session.to_owned());
        let failed = {
            let mut pending = self.pending_model_rebinds.lock();
            let stack = pending.get_mut(&key)?;
            let index = stack.iter().rposition(|record| record.model == model)?;
            let failed = stack.remove(index);
            if index < stack.len() {
                // A newer switch is still in flight: it must keep serving
                // the binding, and its rollback now restores the account
                // (or unbound state) this failed switch moved off.
                stack[index].previous.clone_from(&failed.previous);
                return None;
            }
            if stack.is_empty() {
                pending.remove(&key);
            }
            failed
        };
        // Restore or unbind only while the live binding still names the
        // account the switch moved to and the segment is open, so a
        // binding that moved after the rebind is never clobbered.
        if let Some(previous) = failed.previous {
            if !self.bindings.replace_if(
                org,
                project,
                session,
                &failed.rebound_to,
                previous.clone(),
            ) {
                return None;
            }
            Some(ModelRollback::Restored { from: failed.rebound_to, to: previous })
        } else {
            if !self.bindings.unbind_if_account(org, project, session, &failed.rebound_to) {
                return None;
            }
            Some(ModelRollback::Unbound { from: failed.rebound_to })
        }
    }

    /// The first account in `org`'s walk order (primary pin then
    /// fallbacks) that declares `model`, whatever its loading state;
    /// `None` when the org has no pin or none of its accounts declares
    /// the model. A retired account is never walked, as in selection.
    fn first_declaring_account(&self, org: &str, model: &str) -> Option<AccountKey> {
        let pin = self.org_pins.lock().get(org).cloned()?;
        pin.accounts
            .iter()
            .chain(pin.fallback_accounts.iter())
            .map(|name| AccountKey(name.clone()))
            .find(|key| self.pool.declares_selectable(key, model))
    }

    /// Select the account for an unbound session and bind it only while
    /// the segment is still open and unbound, so a concurrent `/model`
    /// rebind or respawn is never clobbered. An occupied segment returns
    /// the binding that won the insert instead of overwriting it; a closed
    /// segment is refused.
    fn select_and_bind(
        &self,
        org: &str,
        project: &str,
        session: &str,
        model: &str,
    ) -> Result<RouteBinding, RouteSelectionFailure> {
        let _switch = self.model_switch_lock.lock();
        let account = self.select_for(org, model).map_err(RouteSelectionFailure::Select)?;
        match self.bindings.insert_if_absent(org, project, session, account.clone()) {
            InsertOutcome::Inserted => Ok(RouteBinding { account, freshly_bound: true }),
            InsertOutcome::Occupied(existing) => {
                Ok(RouteBinding { account: existing, freshly_bound: false })
            }
            InsertOutcome::Closed => Err(RouteSelectionFailure::Closed {
                org: org.to_owned(),
                project: project.to_owned(),
                session: session.to_owned(),
            }),
        }
    }

    /// Read the real credential and upstream base out of the bound
    /// account's env. `None` when the account carries no credential in
    /// the variable its provider authenticates with.
    fn credential_for(&self, account: &AccountKey) -> Option<(String, String)> {
        let (provider, env) = self.pool.provider_and_env(account)?;
        let variable = credential_variable_for(provider);
        let credential = env.get(variable)?.trim().to_owned();
        if credential.is_empty() || credential == DUMMY_CREDENTIAL {
            return None;
        }
        let upstream = crate::helpers::declared_base_url(&env)
            .map(|v| v.trim_end_matches('/'))
            .filter(|v| !v.is_empty())
            .map_or_else(|| ANTHROPIC_UPSTREAM.to_owned(), str::to_owned);
        Some((upstream, credential))
    }

    /// The reset the account's own usage probe reports for its
    /// exhausted window, when still ahead. Absent for every
    /// non-window-billed account.
    fn probe_reset_for(&self, account: &AccountKey) -> Option<Duration> {
        let now = SystemTime::now();
        let reset = self.pool.usage(&account.0)?.binding_reset_at()?;
        reset.duration_since(now).ok()
    }

    /// The cooldown for a failing response: the response's Retry-After,
    /// else the account's own probe reset, else the configured default.
    fn cooldown_for(&self, account: &AccountKey, headers: &HeaderMap) -> Duration {
        retry_after(headers)
            .or_else(|| self.probe_reset_for(account))
            .unwrap_or_else(|| self.rotation.lock().no_reset_cooldown())
    }

    /// The loud refusal for a forward whose account does not declare
    /// the requested model: logged with the account, org, project,
    /// session and model, and answering 503 with nothing forwarded.
    fn undeclared_model_response(
        account: &AccountKey,
        org: &str,
        project: &str,
        session: &str,
        model: &str,
    ) -> hyper::Response<StreamBody> {
        tracing::warn!(
            target: "forge_gateway::forward",
            event_name = "gateway_bound_model_undeclared",
            account = %account.0,
            org = %org,
            project = %project,
            session = %session,
            model = %model,
            "the bound account does not declare the requested model; nothing was forwarded",
        );
        text_response(
            StatusCode::SERVICE_UNAVAILABLE,
            format!(
                "account '{}' for session '{session}' does not declare model \
                 '{model}'; nothing was forwarded",
                account.0
            ),
        )
    }

    /// The loud refusal for a forward addressed to a closed session
    /// segment: logged and answering 410, nothing forwarded.
    fn closed_session_response(
        org: &str,
        project: &str,
        session: &str,
    ) -> hyper::Response<StreamBody> {
        tracing::debug!(
            target: "forge_gateway::forward",
            event_name = "gateway_closed_session_refused",
            org = %org,
            project = %project,
            session = %session,
            "the forward addressed a closed session segment; nothing was forwarded",
        );
        text_response(
            StatusCode::GONE,
            format!(
                "session '{session}' in org '{org}' has been closed; nothing was \
                 forwarded"
            ),
        )
    }

    /// Selection, or the loud response its failure produces.
    fn select_or_fail(
        &self,
        org: &str,
        project: &str,
        session: &str,
        model: &str,
    ) -> Result<RouteBinding, Box<hyper::Response<StreamBody>>> {
        match self.select_and_bind(org, project, session, model) {
            Ok(binding) => Ok(binding),
            Err(RouteSelectionFailure::Select(SelectFailure::UnknownOrg { org })) => {
                Err(Box::new(text_response(
                    StatusCode::NOT_FOUND,
                    format!("org '{org}' is not known to the gateway"),
                )))
            }
            Err(RouteSelectionFailure::Select(SelectFailure::NoEligibleAccount { model, org })) => {
                Err(Box::new(text_response(
                    StatusCode::SERVICE_UNAVAILABLE,
                    format!(
                        "no account in org '{org}' serves model '{model}'; the session is \
                     unbound and nothing was forwarded"
                    ),
                )))
            }
            Err(RouteSelectionFailure::Select(SelectFailure::BudgetExhausted {
                tried,
                org,
                model,
                reset_in,
            })) => Err(Box::new(text_response(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "every account serving model '{model}' in org '{org}' is cooling; \
                     tried {tried} account(s), soonest reset in {}s",
                    reset_in.as_secs()
                ),
            ))),
            Err(RouteSelectionFailure::Closed { org, project, session }) => {
                Err(Box::new(Self::closed_session_response(&org, &project, &session)))
            }
        }
    }

    /// Apply the rotation triggers the held response proves, then
    /// stream it back untouched - the CLI's retry carries the same
    /// session id, so rotating the binding here is what routes the
    /// retry to the next account.
    fn note_response(
        &self,
        account: &AccountKey,
        org: &str,
        project: &str,
        session: &str,
        status: StatusCode,
        headers: &HeaderMap,
    ) {
        let rejected = header_value_is(headers, "anthropic-ratelimit-unified-status", "rejected")
            || header_value_is(headers, "anthropic-ratelimit-unified-overage-status", "rejected");
        let now = SystemTime::now();
        if status == StatusCode::TOO_MANY_REQUESTS && self.rotation.lock().record_429(account, now)
        {
            let cooldown = self.cooldown_for(account, headers);
            self.rotate_off(account, org, project, session, now + cooldown);
        }
        // The header family marks exhaustion on "the failing response"
        // (spec, Rotation): an account not paying for overage reports
        // `-overage-status: rejected` on every response, successes included.
        if rejected && !status.is_success() {
            let cooldown = self.cooldown_for(account, headers);
            self.rotate_off(account, org, project, session, now + cooldown);
        }
        if status.is_success() {
            self.rotation.lock().reset_streak(account);
        }
    }

    /// Mark `account` exhausted until `until` and drop the session's
    /// binding, so the next request for it re-selects with the
    /// exhausted account skipped.
    fn rotate_off(
        &self,
        account: &AccountKey,
        org: &str,
        project: &str,
        session: &str,
        until: SystemTime,
    ) {
        self.rotation.lock().cool_down(account, until);
        self.bindings.unbind(org, project, session);
        self.note_rotation_changed();
    }

    /// The workspace's `rate_limit_event` report: the CLI told us the
    /// bound account's window is not `allowed`, and the frame's reset
    /// time is the cooldown. Both the exhausted account and the probe
    /// agree on a reset time or its absence; nothing else is read.
    /// A session with no binding (gateway not in use) has nothing to
    /// rotate.
    pub fn report_rate_limit(
        &self,
        org: &str,
        project: &str,
        session: &str,
        reset_at: Option<u64>,
    ) {
        let Some(account) = self.bindings.take_binding(org, project, session) else {
            return;
        };
        let now = SystemTime::now();
        // A zero reset means no usable reset: it would end the cooldown
        // the instant it starts, so the configured default applies.
        let until = reset_at
            .filter(|secs| *secs > 0)
            .map_or(now + self.rotation.lock().no_reset_cooldown(), crate::rotation::reset_instant);
        self.rotation.lock().cool_down(&account, until);
        self.note_rotation_changed();
    }

    /// Whether the rotation is holding `account` out of selection right now -
    /// the cooldown a probe at a window's cap writes.
    ///
    /// A view reads it to state the selection signal without stating the
    /// usage: a probe landing at the cap moves this and nothing on the
    /// account's loading row.
    pub fn is_cooling(&self, account: &AccountKey) -> bool {
        self.rotation.lock().is_cooling_down(account, SystemTime::now())
    }

    /// The env overrides for a respawn that binds `new_session` to
    /// `account` and closes `replaced_session`, taken under the rotation
    /// lock so the cooling check and the bind are one step: `None` when
    /// `require_available` is set and the account is cooling (including
    /// one that started cooling after the caller's selection), so the
    /// caller re-selects and retries. Once the bind lands, pending
    /// `/model` rollbacks for the replaced and new segments are cleared: a
    /// fresh occupant, including a same-id respawn, must not inherit an
    /// old record. Lock order: `model_switch_lock`, then `rotation`, then
    /// `bindings`, then `pending_model_rebinds`; `rotate_off` and
    /// `report_probe_limit` take each lock alone.
    pub fn respawn_binding(
        &self,
        org: &str,
        project: &str,
        new_session: &str,
        replaced_session: &str,
        account: &AccountKey,
        provider: crate::Provider,
        listener_base: &str,
        require_available: bool,
    ) -> Option<HashMap<String, String>> {
        let _switch = self.model_switch_lock.lock();
        let overrides = {
            let rotation = self.rotation.lock();
            if require_available && rotation.is_cooling_down(account, SystemTime::now()) {
                return None;
            }
            let registration = crate::binding::Registration {
                org: org.to_owned(),
                project: project.to_owned(),
                session: new_session.to_owned(),
                account: account.clone(),
                provider,
            };
            self.bindings.respawn_env_overrides(&registration, replaced_session, listener_base)
        };
        if replaced_session != new_session {
            self.clear_pending_model_rebind_locked(org, project, replaced_session);
            self.forget_session_client(org, project, replaced_session);
        }
        self.clear_pending_model_rebind_locked(org, project, new_session);
        Some(overrides)
    }

    /// The usage probe's verdict: a snapshot with any window at the
    /// cap and a reset ahead proves exhaustion until that reset. Every
    /// session bound to the account rotates.
    pub fn report_probe_limit(&self, account: &AccountKey, reset_at: Option<u64>) {
        let now = SystemTime::now();
        let until = reset_at
            .filter(|secs| *secs > 0)
            .map_or(now + self.rotation.lock().no_reset_cooldown(), crate::rotation::reset_instant);
        self.rotation.lock().cool_down(account, until);
        self.bindings.unbind_for_account(account);
        self.note_rotation_changed();
    }
}

/// The `Retry-After` header, as seconds. Zero reads as absent: a
/// cooldown ending the instant it starts is the same as none, and the
/// next arm of the cooldown rule should decide instead.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    headers
        .get(hyper::header::RETRY_AFTER)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .filter(|secs| *secs > 0)
        .map(Duration::from_secs)
}

/// Case-insensitive header comparison against a wire literal.
fn header_value_is(headers: &HeaderMap, name: &str, value: &str) -> bool {
    headers.get(name).and_then(|v| v.to_str().ok()).is_some_and(|v| v.eq_ignore_ascii_case(value))
}

/// How deep a cause chain is walked before it is declared pathological.
/// Real chains from reqwest + hyper are a handful of layers; a custom
/// `source()` that returns itself must not turn a log site into a hang.
const MAX_ERROR_CHAIN_DEPTH: usize = 16;

/// The chain's layers, top first. The bound counts layers visited, not
/// layers kept, so a self-referential `source()` terminates even when every
/// layer renders the same text.
fn error_chain<'a>(
    error: &'a (dyn std::error::Error + 'static),
) -> (Vec<&'a (dyn std::error::Error + 'static)>, bool) {
    let mut layers = vec![error];
    let mut source = error.source();
    let mut truncated = false;
    while let Some(cause) = source {
        if layers.len() >= MAX_ERROR_CHAIN_DEPTH {
            truncated = true;
            break;
        }
        layers.push(cause);
        source = cause.source();
    }
    (layers, truncated)
}

/// The whole cause chain of a failed forward leg on one line,
/// `top -> ... -> root`.
///
/// reqwest's own `Display` is the top layer only, and every actionable fact
/// (DNS, connect, TLS, reset, EMFILE) sits in a `source()` below it, so the
/// top alone cannot tell the failures apart. The leg's two failure sites
/// open differently: a failed send starts at "error sending request for url
/// (...)", while a body that fails after the response started starts at
/// "error decoding response body".
fn describe_error_chain(error: &(dyn std::error::Error + 'static)) -> String {
    let (layers, truncated) = error_chain(error);
    let mut parts: Vec<String> = Vec::new();
    for layer in layers {
        let text = layer.to_string();
        // A transparent wrapper renders its cause's text; keeping one copy
        // and walking past it is what still reaches the root.
        if parts.last().is_some_and(|last| *last == text) {
            continue;
        }
        parts.push(text);
    }
    // Without the marker a capped chain ends mid-walk and its last line
    // reads as the root.
    if truncated {
        parts.push(format!("... (truncated at {MAX_ERROR_CHAIN_DEPTH} layers)"));
    }
    parts.join(" -> ")
}

/// The transport-level shape of a failed forward leg.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ForwardFailureKind {
    Dns,
    Connect,
    Tls,
    Reset,
    Closed,
    Timeout,
    Fd,
    Http2,
    Other,
}

impl ForwardFailureKind {
    fn as_str(self) -> &'static str {
        match self {
            Self::Dns => "dns",
            Self::Connect => "connect",
            Self::Tls => "tls",
            Self::Reset => "reset",
            Self::Closed => "closed",
            Self::Timeout => "timeout",
            Self::Fd => "fd",
            Self::Http2 => "http2",
            Self::Other => "other",
        }
    }
}

/// Read the transport failure's kind out of the whole chain.
///
/// String matching rather than downcasts: the layer that carries the cause
/// is a different crate's error type on every reqwest release, and matching
/// words keeps one mechanism for the kinds reqwest has no predicate for
/// (tls, reset, closed, fd, http2). Precedence runs most specific first -
/// EMFILE is a connect failure by position but its own problem by cause, and
/// both "connection reset by peer" and "connection closed" contain
/// "connect".
///
/// The top layer is skipped when a cause sits below it: reqwest's send top
/// `Display` embeds the request URL, so a host carrying "ssl" or "dns"
/// would otherwise decide the kind, and the stream top ("error decoding
/// response body") names no cause either. A flat error has no wrapper, so
/// its own text is still read.
fn classify_forward_failure(error: &(dyn std::error::Error + 'static)) -> ForwardFailureKind {
    const NEEDLES: &[(ForwardFailureKind, &[&str])] = &[
        (ForwardFailureKind::Fd, &["too many open files", "os error 24", "emfile"]),
        (
            ForwardFailureKind::Dns,
            &[
                "dns",
                "lookup address",
                "name or service not known",
                "name resolution",
                "nodename nor servname",
            ],
        ),
        (ForwardFailureKind::Tls, &["tls", "ssl", "certificate"]),
        (ForwardFailureKind::Timeout, &["timed out", "timeout"]),
        (ForwardFailureKind::Reset, &["reset"]),
        (ForwardFailureKind::Closed, &["closed", "broken pipe", "eof"]),
        (ForwardFailureKind::Connect, &["connect", "refused", "unreachable", "network is down"]),
        // Last, because h2's own words sit beside causes the kinds above
        // already answer for: a peer close below the wrapper stays
        // "closed", and REFUSED_STREAM's "refused" stays "connect".
        (ForwardFailureKind::Http2, &["http2 error", "stream error", "unspecific protocol error"]),
    ];
    let (layers, _) = error_chain(error);
    let layers: Vec<String> =
        layers.iter().map(|layer| layer.to_string().to_ascii_lowercase()).collect();
    let candidates = if layers.len() > 1 { &layers[1..] } else { &layers[..] };
    for (kind, needles) in NEEDLES {
        if candidates.iter().any(|layer| needles.iter().any(|needle| layer.contains(needle))) {
            return *kind;
        }
    }
    ForwardFailureKind::Other
}

#[async_trait::async_trait]
impl RouteHandler for Gateway {
    async fn route(&self, request: Request<Bytes>) -> hyper::Response<StreamBody> {
        let (parts, body) = request.into_parts();
        let segments: Vec<&str> = parts.uri.path().split('/').filter(|s| !s.is_empty()).collect();
        if segments.len() < 4 {
            return text_response(StatusCode::NOT_FOUND, "not found");
        }
        let (org, project, session) = (segments[0], segments[1], segments[2]);
        let api_path = segments[3..].join("/");

        // The CLI's connectivity probe. 404 is the answer it proceeds
        // on; no upstream leg, no credentials.
        if api_path == "api/hello" {
            return text_response(StatusCode::NOT_FOUND, "not found");
        }
        if parts.method != Method::POST || api_path != "v1/messages" {
            return text_response(StatusCode::NOT_FOUND, "not found");
        }

        let (mut spliced, model) = match splice_model(&body, None) {
            Ok(spliced) => spliced,
            Err(error) => return text_response(StatusCode::BAD_REQUEST, error.to_string()),
        };

        // A bound session keeps its account while that account declares the
        // model in the body, directly or through an alias. A model it does
        // not declare is refused loudly: forwarding it would ask an upstream
        // to serve a model this account was never selected for. An unbound
        // session selects now, from the model in its own body and the org
        // named in its path; the selection failure names both. A binding
        // another writer landed between the read and this route's insert
        // wins, so the bound-model gate judges that account too.
        let (account, freshly_bound) = match self.bindings.binding_for(org, project, session) {
            Some(bound) if self.pool.declares(&bound, &model) => (bound, false),
            Some(bound) => {
                return Self::undeclared_model_response(&bound, org, project, session, &model);
            }
            None => {
                if self.bindings.is_closed(org, project, session) {
                    return Gateway::closed_session_response(org, project, session);
                }
                match self.select_or_fail(org, project, session, &model) {
                    Ok(binding) if self.pool.declares(&binding.account, &model) => {
                        (binding.account, binding.freshly_bound)
                    }
                    Ok(binding) => {
                        if binding.freshly_bound {
                            self.bindings.unbind_if_account(
                                org,
                                project,
                                session,
                                &binding.account,
                            );
                        }
                        return Self::undeclared_model_response(
                            &binding.account,
                            org,
                            project,
                            session,
                            &model,
                        );
                    }
                    Err(response) => return *response,
                }
            }
        };
        let Some((upstream, credential)) = self.credential_for(&account) else {
            return text_response(
                StatusCode::SERVICE_UNAVAILABLE,
                format!(
                    "account '{}' has no usable credential for session '{session}'; \
                     nothing was forwarded",
                    account.0
                ),
            );
        };

        // An OpenRouter account carries a `provider` object the client
        // never sends: the model's own block, looked up by the body's
        // spelling first and the declared name that spelling resolves to
        // after. The lookup runs before the slug splice below rewrites the
        // body's spelling. Every other account forwards byte for byte.
        let is_openrouter = self.pool.provider(&account) == Some(crate::Provider::Openrouter);
        if is_openrouter && let Some(routing) = self.model_routing_for(&account, &model) {
            let provider_json = match serde_json::to_string(&routing) {
                Ok(json) => json,
                Err(error) => {
                    return text_response(
                        StatusCode::BAD_REQUEST,
                        format!(
                            "session '{session}' has a provider-routing block that does not \
                             serialize: {error}; nothing was forwarded"
                        ),
                    );
                }
            };
            match splice_provider(&spliced, &provider_json) {
                Ok(next) => spliced = next,
                Err(error) => {
                    return text_response(
                        StatusCode::BAD_REQUEST,
                        format!(
                            "session '{session}' cannot take its provider-routing block: \
                             {error}; nothing was forwarded"
                        ),
                    );
                }
            }
        }

        let query = match parts.uri.query() {
            Some(q) => format!("?{q}"),
            None => "?beta=true".to_owned(),
        };

        let url = format!("{upstream}/v1/messages{query}");

        // The body carries the canonical model name; the upstream may
        // spell it differently. When the account declares a slug for
        // the model, splice the slug in - never deserializing.
        let spliced = match self.pool.model_slug_for(&account, &model) {
            Some(slug) => {
                splice_model(&spliced, Some(&slug)).map(|(body, _)| body).unwrap_or(spliced)
            }
            None => spliced,
        };

        // A config reload can remove the model's declaration from the
        // account after the gate or selection read it; re-read it here
        // so the request never reaches an upstream on an account that
        // no longer declares the model. A binding this request inserted
        // is this request's own: clear it before refusing, so the next
        // request selects again rather than landing on the stale account.
        // An earlier binding stays where it was.
        if !self.pool.declares(&account, &model) {
            if freshly_bound {
                self.bindings.unbind_if_account(org, project, session, &account);
            }
            return Self::undeclared_model_response(&account, org, project, session, &model);
        }

        // The CLI's headers forward verbatim - anthropic-beta,
        // anthropic-version, user-agent, x-app: the betas and the API
        // version are entitlements the upstream validates, and dropping
        // them changes what the request is allowed to do. The
        // credentials are the exception: both header forms are stripped
        // (HeaderMap keys are case-insensitive, and remove() clears
        // every value under the name), then the real credential is
        // attached. Framing headers go: reqwest derives them from the
        // spliced bytes, which is what keeps a rewrite from leaving a
        // stale length behind.
        let mut outbound_headers = parts.headers;
        while outbound_headers.remove(hyper::header::AUTHORIZATION).is_some() {}
        while outbound_headers.remove("x-api-key").is_some() {}
        outbound_headers.remove(hyper::header::HOST);
        outbound_headers.remove(CONTENT_LENGTH);
        outbound_headers.remove(hyper::header::TRANSFER_ENCODING);

        let client = match self.client_for_session(org, project, session).await {
            Ok(client) => client,
            Err(error) => {
                tracing::warn!(
                    target: "forge_gateway::forward",
                    event_name = "gateway_forward_client_failed",
                    account = %account.0,
                    org = %org,
                    project = %project,
                    session = %session,
                    model = %model,
                    upstream = %url,
                    error = %error,
                    "the forward's per-session client could not be built; the 502 body carries the cause",
                );
                return text_response(
                    StatusCode::BAD_GATEWAY,
                    format!("upstream request failed: {error}"),
                );
            }
        };
        let send_started = tokio::time::Instant::now();
        let upstream_response = match client
            .post(url.as_str())
            .headers(outbound_headers)
            .header(hyper::header::AUTHORIZATION, format!("Bearer {credential}"))
            .body(spliced)
            .send()
            .await
        {
            Ok(response) => response,
            Err(error) => {
                // The CLI's retry loop has no cause to act on: its frame
                // carries this body and nothing else. The chain is the only
                // place DNS, connect, TLS, reset and EMFILE differ, and this
                // is forge's own problem rather than the session's, so it
                // logs at warn with everything a reader needs to act.
                let kind = classify_forward_failure(&error);
                let chain = describe_error_chain(&error);
                tracing::warn!(
                    target: "forge_gateway::forward",
                    event_name = "gateway_forward_failed",
                    account = %account.0,
                    org = %org,
                    project = %project,
                    session = %session,
                    model = %model,
                    upstream = %url,
                    kind = kind.as_str(),
                    elapsed_ms = send_started.elapsed().as_millis(),
                    error_chain = %chain,
                    "the forward's upstream send failed; the 502 the CLI retries carries no cause",
                );
                return text_response(
                    StatusCode::BAD_GATEWAY,
                    format!("upstream request failed: {error}"),
                );
            }
        };

        // The upstream's headers stream back with the status -
        // retry-after, request-id and the rate-limit set are the CLI's
        // backoff inputs, and dropping them degrades it to blind
        // pacing. Framing headers are omitted: hyper re-frames the
        // streamed body itself.
        let status = upstream_response.status();
        let response_headers = upstream_response.headers().clone();
        self.note_response(&account, org, project, session, status, &response_headers);
        let mut response = hyper::Response::builder()
            .status(StatusCode::from_u16(status.as_u16()).unwrap_or(StatusCode::BAD_GATEWAY));
        for (name, value) in upstream_response.headers() {
            if name == CONTENT_LENGTH || name == TRANSFER_ENCODING {
                continue;
            }
            response = response.header(name, value);
        }
        // The head is already on the wire, so a body failure can only be a
        // cut to the CLI - there is no status left to change and nothing
        // left to rewrite. What the CLI retries with is a truncated stream
        // carrying no cause, and the chain is the only place a reset, a
        // timeout and an upstream that died mid-turn differ. The leg is
        // forge's own rather than the session's work, so it logs at warn
        // with everything a reader needs to act, the provider's request id
        // included: that id is the correlation key to raise the cut with
        // the provider.
        let stream_started = std::time::Instant::now();
        let stream_account = account.0;
        let stream_org = org.to_owned();
        let stream_project = project.to_owned();
        let stream_session = session.to_owned();
        let stream_model = model;
        let stream_url = url;
        // The call record's fallback key: the response's own generation
        // id, which OpenRouter sends under `x-generation-id` and, on the
        // Anthropic-compatible wire, also under `request-id`. Only a
        // `gen-`-prefixed value names a lookup that can answer.
        let generation_id = ["x-generation-id", "request-id"].iter().find_map(|name| {
            response_headers
                .get(*name)
                .and_then(|value| value.to_str().ok())
                .filter(|value| value.starts_with("gen-"))
                .map(str::to_owned)
        });
        let stall_context = StallContext {
            account: stream_account.clone(),
            org: stream_org.clone(),
            project: stream_project.clone(),
            session: stream_session.clone(),
            model: stream_model.clone(),
            upstream: stream_url.clone(),
            status: status.as_u16(),
            request_id: response_headers
                .get("request-id")
                .and_then(|value| value.to_str().ok())
                .unwrap_or_default()
                .to_owned(),
            send_started,
        };
        let call_context = is_openrouter.then(|| CallContext {
            client: client.clone(),
            // The generation endpoint hangs off the account's base, not
            // off the messages path the stream's URL carries.
            upstream: upstream.clone(),
            credential: credential.clone(),
            account: stream_account.clone(),
            org: stream_org.clone(),
            project: stream_project.clone(),
            session: stream_session.clone(),
            requested_model: stream_model.clone(),
            generation_id,
            lookup_timeout: *self.generation_lookup_timeout.lock(),
        });
        let stream_headers = response_headers;
        let mapped = upstream_response.bytes_stream().map(move |chunk| {
            chunk.map(Frame::data).map_err(|error| {
                let kind = classify_forward_failure(&error);
                let chain = describe_error_chain(&error);
                let request_id = stream_headers
                    .get("request-id")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default();
                tracing::warn!(
                    target: "forge_gateway::forward",
                    event_name = "gateway_forward_stream_failed",
                    account = %stream_account,
                    org = %stream_org,
                    project = %stream_project,
                    session = %stream_session,
                    model = %stream_model,
                    upstream = %stream_url,
                    request_id = %request_id,
                    status = status.as_u16(),
                    kind = kind.as_str(),
                    stream_elapsed_ms = stream_started.elapsed().as_millis(),
                    error_chain = %chain,
                    "the forward's upstream body failed after the response started; the CLI got a cut response",
                );
                Box::new(error) as BoxError
            })
        });
        let stalled = StalledStream::new(
            Box::pin(mapped),
            StallBounds {
                first_content: self.first_content_timeout,
                content_idle: self.content_idle_timeout,
            },
            stall_context,
        );
        // The call's record rides only an OpenRouter forward: every other
        // account keeps the exact chain it has always had.
        let stream: Pin<Box<dyn Stream<Item = Result<Frame<Bytes>, BoxError>> + Send + Sync>> =
            match call_context {
                Some(context) => Box::pin(ObservedStream::new(stalled, context)),
                None => Box::pin(stalled),
            };
        let streamed: StreamBody =
            http_body_util::combinators::BoxBody::new(http_body_util::StreamBody::new(stream));
        match response.body(streamed) {
            Ok(response) => response,
            Err(error) => {
                text_response(StatusCode::BAD_GATEWAY, format!("response build failed: {error}"))
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::binding::Registration;
    use crate::listener::GatewayListener;
    use hyper::header::CONTENT_TYPE;
    use std::collections::HashMap;
    use std::net::Ipv4Addr;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::{Duration, Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    /// One request the stub upstream received.
    #[derive(Debug, Clone)]
    struct Recorded {
        path_with_query: String,
        headers: HashMap<String, Vec<String>>,
        body: String,
    }

    impl Recorded {
        fn all(&self, name: &str) -> Vec<&str> {
            self.headers
                .iter()
                .filter(|(k, _)| k.eq_ignore_ascii_case(name))
                .flat_map(|(_, v)| v.iter().map(String::as_str))
                .collect()
        }

        fn first(&self, name: &str) -> Option<&str> {
            self.all(name).into_iter().next()
        }
    }

    /// What the stub's body does after its head.
    #[derive(Clone, Copy, Debug)]
    enum StubBody {
        /// The healthy shape: one more chunk after the gap, then the end.
        Complete,
        /// An upstream that dies mid-response: the head and the first
        /// chunk are on the wire, then the body aborts.
        Cut,
        /// Only SSE comment keepalives, forever: an upstream that opened
        /// the response and never answers. Comment lines are split across
        /// chunks so partial-line state is exercised.
        CommentsForever,
        /// The same, CRLF-framed with a blank `\r\n` line between
        /// keepalives, which is how an SSE stream that uses CRLF
        /// separates its lines.
        CommentsForeverCrlf,
        /// Nothing at all after the head: the body never yields and never
        /// ends, so only a timer can cut it.
        Silent,
        /// One real data chunk, then comment keepalives forever.
        ContentThenCommentsForever,
        /// Comments interleaved between real deltas for long enough that
        /// a healthy stream outlives a short first-content bound, then a
        /// clean end.
        HealthyWithComments,
        /// Real deltas every gap for about 1.6 s, then a clean end.
        LongHealthy,
        /// A plain JSON body split across a line, no SSE framing.
        PlainJson,
        /// The OpenRouter call-record shape: a `message_start` naming the
        /// served model and host, a content delta carrying a marker no
        /// record may repeat, and a `message_delta` carrying the cost.
        CallRecord,
        /// The same without the provider, so only the generation lookup
        /// can name the host, and with no cost, so only the lookup can
        /// fill that either.
        CallRecordUnnamed,
        /// The same without the provider, with a cost the stream carries:
        /// the lookup's cost must not displace it.
        CallRecordUnnamedWithCost,
        /// A `message_start` and then the body aborts: the call began and
        /// its stream was cut, which still owes its one record.
        CallRecordCut,
        /// The call-record shape framed with bare `\r` line ends, which
        /// SSE treats as line boundaries too.
        CallRecordCr,
        /// A `message_start` naming neither model nor provider, so only
        /// the generation lookup can fill either.
        CallRecordNoModel,
        /// One `data:` line past the observer's line bound, then the
        /// stream ends: every byte forwards, observation gives up.
        OversizedLine,
        /// One **valid** `message_start` line of exactly the observer's
        /// line bound, then the stream ends: it is observed and records.
        AtBoundLine,
        /// A valid `message_start`, then one line past the observer's
        /// bound, then the stream ends: the call was seen begin,
        /// observation gave up after it, and the record is partial.
        StartThenOversizedLine,
        /// Two lines past the observer's bound, one after the other: the
        /// stream gives up once, on the first.
        TwoOversizedLines,
    }

    /// A stub upstream that records what arrived and streams the body
    /// [`StubBody`] describes, with chunks separated by `chunk_delay`, so
    /// a buffering gateway is measurable from the client side.
    struct RecordingUpstream {
        requests: Arc<parking_lot::Mutex<Vec<Recorded>>>,
        chunk_delay: Duration,
        /// The shape of the body the stub streams back.
        body: StubBody,
        /// One scripted (status, extra headers) pair per request.
        script: ScriptHandle,
        /// One scripted answer per generation lookup, in order; unscripted
        /// lookups get the healthy default body.
        generation: GenerationScript,
    }

    type ScriptHandle =
        Arc<parking_lot::Mutex<std::collections::VecDeque<(u16, Vec<(String, String)>)>>>;

    /// One scripted answer for a generation lookup.
    #[derive(Clone, Debug)]
    enum GenerationAnswer {
        /// A complete body, served with its own `Content-Length`.
        Fixed { status: u16, body: String },
        /// A valid JSON body streamed in chunks with no `Content-Length`,
        /// measuring past the lookup's bound.
        ChunkedOversized,
        /// Headers only: the body never yields and never ends, so only the
        /// lookup's own bound can end it.
        Silent,
    }

    type GenerationScript = Arc<parking_lot::Mutex<std::collections::VecDeque<GenerationAnswer>>>;

    #[async_trait::async_trait]
    impl RouteHandler for RecordingUpstream {
        async fn route(&self, request: Request<Bytes>) -> hyper::Response<StreamBody> {
            let mut headers: HashMap<String, Vec<String>> = HashMap::new();
            for (name, value) in request.headers() {
                let entry = headers.entry(name.as_str().to_ascii_lowercase()).or_default();
                entry.push(String::from_utf8_lossy(value.as_bytes()).into_owned());
            }
            self.requests.lock().push(Recorded {
                path_with_query: request
                    .uri()
                    .path_and_query()
                    .map(|p| p.as_str().to_owned())
                    .unwrap_or_default(),
                headers,
                body: String::from_utf8_lossy(request.body()).into_owned(),
            });
            // The call record's fallback lookup: one generation read. A
            // scripted answer pops first; the default names the serving
            // host and the cost it measured.
            if request.method() == Method::GET && request.uri().path() == "/v1/generation" {
                match self.generation.lock().pop_front() {
                    Some(GenerationAnswer::Fixed { status, body }) => {
                        return text_response(
                            StatusCode::from_u16(status).expect("test status"),
                            body,
                        );
                    }
                    Some(GenerationAnswer::ChunkedOversized) => {
                        // A valid JSON body split across chunks, with no
                        // Content-Length: only a reader that bounds what
                        // it reads can stop it.
                        let stream = futures_util::stream::iter((0..75).map(|step| {
                            let bytes = if step == 0 {
                                Bytes::from_static(br#"{"data":{"provider_name":"Baidu","pad":""#)
                            } else if step == 74 {
                                Bytes::from_static(b"\"}}")
                            } else {
                                Bytes::from(vec![b'a'; 1024])
                            };
                            Ok::<Frame<Bytes>, BoxError>(Frame::data(bytes))
                        }));
                        return hyper::Response::builder()
                            .status(StatusCode::OK)
                            .header(CONTENT_TYPE, "application/json")
                            .body(http_body_util::combinators::BoxBody::new(
                                http_body_util::StreamBody::new(stream),
                            ))
                            .expect("static response parts always build");
                    }
                    Some(GenerationAnswer::Silent) => {
                        // The head is sent and the body never yields: only
                        // the lookup's own bound can end the request.
                        let stream =
                            futures_util::stream::pending::<Result<Frame<Bytes>, BoxError>>();
                        return hyper::Response::builder()
                            .status(StatusCode::OK)
                            .header(CONTENT_TYPE, "application/json")
                            .body(http_body_util::combinators::BoxBody::new(
                                http_body_util::StreamBody::new(stream),
                            ))
                            .expect("static response parts always build");
                    }
                    None => {
                        return text_response(
                            StatusCode::OK,
                            r#"{"data":{"provider_name":"Baidu","model":"zai-org/glm-5.3-flash","total_cost":0.0000046314}}"#
                                .to_owned(),
                        );
                    }
                }
            }
            // Each scripted (status, headers) pair answers one request;
            // unscripted requests get the healthy default. A scripted
            // header overrides its default rather than stacking a
            // second value under the same name.
            let (status, extra) =
                self.script.lock().pop_front().unwrap_or((StatusCode::OK.as_u16(), Vec::new()));
            let scripted = |name: &str| extra.iter().any(|(n, _)| n.eq_ignore_ascii_case(name));
            let delay = self.chunk_delay;
            let body = self.body;
            let stream = futures_util::stream::unfold(
                (0usize, delay, body),
                move |state: (usize, Duration, StubBody)| async move {
                    let (step, delay, body) = state;
                    let frame = |bytes: &'static [u8]| {
                        Ok::<Frame<Bytes>, BoxError>(Frame::data(Bytes::from_static(bytes)))
                    };
                    match body {
                        StubBody::Complete => match step {
                            0 => Some((frame(b"event: first\n"), (1, delay, body))),
                            1 => {
                                tokio::time::sleep(delay).await;
                                Some((frame(b"event: second\n"), (2, delay, body)))
                            }
                            _ => None,
                        },
                        StubBody::Cut => match step {
                            0 => Some((frame(b"event: first\n"), (1, delay, body))),
                            1 => {
                                tokio::time::sleep(delay).await;
                                Some((
                                    Err(Box::new(std::io::Error::new(
                                        std::io::ErrorKind::ConnectionReset,
                                        "stub upstream died mid-response",
                                    )) as BoxError),
                                    (2, delay, body),
                                ))
                            }
                            _ => None,
                        },
                        StubBody::CommentsForever => {
                            tokio::time::sleep(delay).await;
                            let bytes: &'static [u8] =
                                if step % 2 == 0 { b": OPENROUTER " } else { b"PROCESSING\n" };
                            Some((frame(bytes), (step + 1, delay, body)))
                        }
                        StubBody::CommentsForeverCrlf => {
                            tokio::time::sleep(delay).await;
                            Some((
                                frame(b": OPENROUTER PROCESSING\r\n\r\n"),
                                (step + 1, delay, body),
                            ))
                        }
                        StubBody::Silent => {
                            std::future::pending::<()>().await;
                            None
                        }
                        StubBody::ContentThenCommentsForever => {
                            if step == 0 {
                                Some((frame(b"data: hello\n\n"), (1, delay, body)))
                            } else {
                                tokio::time::sleep(delay).await;
                                Some((frame(b": keepalive\n"), (step + 1, delay, body)))
                            }
                        }
                        StubBody::HealthyWithComments => {
                            if step >= 40 {
                                None
                            } else {
                                tokio::time::sleep(delay).await;
                                let bytes: &'static [u8] = if step % 2 == 0 {
                                    b": keepalive\n"
                                } else {
                                    b"data: delta\n\n"
                                };
                                Some((frame(bytes), (step + 1, delay, body)))
                            }
                        }
                        StubBody::LongHealthy => {
                            if step >= 8 {
                                None
                            } else {
                                tokio::time::sleep(delay).await;
                                Some((frame(b"data: delta\n\n"), (step + 1, delay, body)))
                            }
                        }
                        StubBody::PlainJson => match step {
                            0 => Some((frame(b"{\"ok\":"), (1, delay, body))),
                            1 => {
                                tokio::time::sleep(delay).await;
                                Some((frame(b"true}"), (2, delay, body)))
                            }
                            _ => None,
                        },
                        StubBody::CallRecord => match step {
                            0 => Some((frame(b"event: message_start\n"), (1, delay, body))),
                            1 => Some((
                                frame(
                                    b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"zai-org/glm-5.3-flash\",\"provider\":\"Baidu\"}}\n\n",
                                ),
                                (2, delay, body),
                            )),
                            2 => Some((
                                frame(
                                    b"data: {\"type\":\"content_block_delta\",\"delta\":{\"text\":\"stub-secret-content\"}}\n\n",
                                ),
                                (3, delay, body),
                            )),
                            3 => Some((
                                frame(
                                    b"data: {\"type\":\"message_delta\",\"usage\":{\"cost\":0.0000046314}}\n\n",
                                ),
                                (4, delay, body),
                            )),
                            _ => None,
                        },
                        StubBody::CallRecordUnnamed => match step {
                            0 => Some((frame(b"event: message_start\n"), (1, delay, body))),
                            1 => Some((
                                frame(
                                    b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"streamed-model\"}}\n\n",
                                ),
                                (2, delay, body),
                            )),
                            _ => None,
                        },
                        StubBody::CallRecordCr => match step {
                            0 => Some((
                                frame(
                                    b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"cr-framed\",\"provider\":\"Baidu\"}}\r\r",
                                ),
                                (1, delay, body),
                            )),
                            _ => None,
                        },
                        StubBody::CallRecordUnnamedWithCost => match step {
                            0 => Some((
                                frame(
                                    b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"streamed-model\"}}\n\n",
                                ),
                                (1, delay, body),
                            )),
                            1 => Some((
                                frame(
                                    b"data: {\"type\":\"message_delta\",\"usage\":{\"cost\":0.0000123}}\n\n",
                                ),
                                (2, delay, body),
                            )),
                            _ => None,
                        },
                        StubBody::CallRecordNoModel => match step {
                            0 => Some((
                                frame(b"data: {\"type\":\"message_start\",\"message\":{}}\n\n"),
                                (1, delay, body),
                            )),
                            _ => None,
                        },
                        StubBody::CallRecordCut => match step {
                            0 => Some((
                                frame(
                                    b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"cut-model\",\"provider\":\"Baidu\"}}\n\n",
                                ),
                                (1, delay, body),
                            )),
                            1 => {
                                tokio::time::sleep(delay).await;
                                Some((
                                    Err(Box::new(std::io::Error::new(
                                        std::io::ErrorKind::ConnectionReset,
                                        "stub upstream died after the start",
                                    )) as BoxError),
                                    (2, delay, body),
                                ))
                            }
                            _ => None,
                        },
                        StubBody::OversizedLine => {
                            // A **valid** `message_start` line padded to 70
                            // KiB: past the observer's 64 KiB bound, so the
                            // bound disables observation and no record lands;
                            // without the bound the line would parse and a
                            // record would. The bytes still forward whole.
                            if step == 0 {
                                Some((
                                    frame(
                                        b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"padded-model\",\"provider\":\"Baidu\"},\"pad\":\"",
                                    ),
                                    (1, delay, body),
                                ))
                            } else if step <= 70 {
                                Some((
                                    Ok(Frame::data(Bytes::from(vec![b'a'; 1024]))),
                                    (step + 1, delay, body),
                                ))
                            } else if step == 71 {
                                Some((frame(b"\"}\n"), (72, delay, body)))
                            } else {
                                None
                            }
                        }
                        StubBody::AtBoundLine => {
                            // A **valid** `message_start` line measuring
                            // exactly the observer's bound: at it, not
                            // past it, so it is classified and records.
                            if step == 0 {
                                let head: &[u8] = b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"at-bound\",\"provider\":\"Baidu\"},\"pad\":\"";
                                let tail: &[u8] = b"\"}\n";
                                // The line excludes its own terminating
                                // `\n`, which the tail carries last.
                                let pad = OBSERVED_LINE_LIMIT - head.len() - tail.len() + 1;
                                let mut bytes = Vec::with_capacity(head.len() + pad + tail.len());
                                bytes.extend_from_slice(head);
                                bytes.extend(std::iter::repeat_n(b'a', pad));
                                bytes.extend_from_slice(tail);
                                Some((
                                    Ok(Frame::data(Bytes::from(bytes))),
                                    (1, delay, body),
                                ))
                            } else {
                                None
                            }
                        }
                        StubBody::StartThenOversizedLine => match step {
                            0 => Some((
                                frame(
                                    b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"partial-model\",\"provider\":\"Baidu\"}}\n\n",
                                ),
                                (1, delay, body),
                            )),
                            // One unbroken line past the bound: observation
                            // gives up after the start was seen.
                            1 => Some((
                                Ok(Frame::data(Bytes::from(vec![
                                    b'a';
                                    OBSERVED_LINE_LIMIT + 1024
                                ]))),
                                (2, delay, body),
                            )),
                            2 => Some((frame(b"\n"), (3, delay, body))),
                            _ => None,
                        },
                        StubBody::TwoOversizedLines => match step {
                            0 | 2 => Some((
                                Ok(Frame::data(Bytes::from(vec![
                                    b'a';
                                    OBSERVED_LINE_LIMIT + 1024
                                ]))),
                                (step + 1, delay, body),
                            )),
                            1 | 3 => Some((frame(b"\n"), (step + 1, delay, body))),
                            _ => None,
                        },
                    }
                },
            );
            let mut builder = hyper::Response::builder()
                .status(StatusCode::from_u16(status).expect("test status"))
                .header(CONTENT_TYPE, "text/event-stream");
            if !scripted("request-id") {
                builder = builder.header("request-id", "req-test");
            }
            if !scripted("retry-after") {
                builder = builder.header("retry-after", "30");
            }
            if !scripted("anthropic-ratelimit-unified-status") {
                builder = builder.header("anthropic-ratelimit-unified-status", "allowed");
            }
            for (name, value) in extra {
                builder = builder.header(name, value);
            }
            builder
                .body(http_body_util::combinators::BoxBody::new(http_body_util::StreamBody::new(
                    stream,
                )))
                .expect("static response parts always build")
        }
    }

    /// The SSE body the connection stub answers every keep-alive request
    /// with: a complete `message_start` naming the provider, so the
    /// observed record needs no generation lookup.
    const CONNECTION_STUB_BODY: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"model\":\"zai-org/glm-5.3-flash\",\"provider\":\"Baidu\"}}\n\n";

    /// The SSE body for the generation-lookup test: a complete
    /// `message_start` naming no provider, so only the lookup can name
    /// the serving host.
    const GENERATION_STUB_BODY: &str = "event: message_start\ndata: {\"type\":\"message_start\",\"message\":{\"id\":\"msg_1\",\"content\":[]}}\n\n";

    /// A raw HTTP/1.1 upstream that counts the TCP connections it accepts
    /// and the requests it answers, so a test can tell how many forward
    /// clients connected.
    struct ConnectionStub {
        url: String,
        connections: Arc<AtomicUsize>,
        requests: Arc<AtomicUsize>,
    }

    async fn start_connection_stub() -> ConnectionStub {
        start_connection_stub_with(CONNECTION_STUB_BODY, "").await
    }

    async fn start_connection_stub_with(
        body: &'static str,
        extra_headers: &'static str,
    ) -> ConnectionStub {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("connection stub bind");
        let addr = listener.local_addr().expect("connection stub addr");
        let connections = Arc::new(AtomicUsize::new(0));
        let requests = Arc::new(AtomicUsize::new(0));
        let accepted = Arc::clone(&connections);
        let served = Arc::clone(&requests);
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                accepted.fetch_add(1, Ordering::SeqCst);
                let served = Arc::clone(&served);
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut scratch = [0u8; 1024];
                    loop {
                        let head_end = loop {
                            if let Some(index) =
                                buffer.windows(4).position(|window| window == b"\r\n\r\n")
                            {
                                break index + 4;
                            }
                            match stream.read(&mut scratch).await {
                                Ok(0) | Err(_) => return,
                                Ok(read) => buffer.extend_from_slice(&scratch[..read]),
                            }
                        };
                        let head = String::from_utf8_lossy(&buffer[..head_end]).into_owned();
                        buffer.drain(..head_end);
                        let content_length = head
                            .lines()
                            .find_map(|line| {
                                let (name, value) = line.split_once(':')?;
                                if name.eq_ignore_ascii_case("content-length") {
                                    value.trim().parse::<usize>().ok()
                                } else {
                                    None
                                }
                            })
                            .unwrap_or(0);
                        while buffer.len() < content_length {
                            match stream.read(&mut scratch).await {
                                Ok(0) | Err(_) => return,
                                Ok(read) => buffer.extend_from_slice(&scratch[..read]),
                            }
                        }
                        buffer.drain(..content_length);
                        served.fetch_add(1, Ordering::SeqCst);
                        let response = format!(
                            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\n{extra_headers}content-length: {}\r\n\r\n{body}",
                            body.len(),
                        );
                        if stream.write_all(response.as_bytes()).await.is_err() {
                            return;
                        }
                    }
                });
            }
        });
        ConnectionStub { url: format!("http://{addr}"), connections, requests }
    }

    /// A free port, for the stub and the listener under test.
    async fn free_port() -> u16 {
        let probe = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.expect("probe");
        probe.local_addr().expect("addr").port()
    }

    struct Harness {
        /// The URL a CLI was told to talk to.
        client_url: String,
        /// The stub upstream, so a test that rewrites the pool's env can
        /// keep the request off the real network.
        upstream_url: String,
        gateway: Arc<Gateway>,
        requests: Arc<parking_lot::Mutex<Vec<Recorded>>>,
        script: ScriptHandle,
        /// Scripted generation-lookup answers, in order.
        generation: GenerationScript,
    }

    /// The host the harness builds its forward client through, so the
    /// leg runs against the port's own construction rather than a
    /// hand-built client. `calls`, when present, counts client builds for
    /// the per-session tests.
    struct TestHost {
        calls: Option<Arc<AtomicUsize>>,
    }

    #[async_trait::async_trait]
    impl crate::ProviderHost for TestHost {
        fn http_client(&self, _timeout: Duration) -> Result<reqwest::Client, String> {
            unreachable!("the forward harness runs no probe")
        }

        fn streaming_http_client(
            &self,
            connect_timeout: Duration,
            idle_timeout: Duration,
        ) -> Result<reqwest::Client, String> {
            if let Some(calls) = self.calls.as_ref() {
                calls.fetch_add(1, Ordering::SeqCst);
            }
            reqwest::Client::builder()
                .connect_timeout(connect_timeout)
                .read_timeout(idle_timeout)
                .build()
                .map_err(|e| e.to_string())
        }

        async fn user_agent(&self) -> Result<String, String> {
            unreachable!("the forward harness runs no probe")
        }
    }

    /// Always refuses to build a client, with a fixed message. `calls`
    /// counts the attempts so a test can prove a failure is not cached.
    struct FailingHost {
        calls: Arc<AtomicUsize>,
    }

    #[async_trait::async_trait]
    impl crate::ProviderHost for FailingHost {
        fn http_client(&self, _timeout: Duration) -> Result<reqwest::Client, String> {
            unreachable!("the forward harness runs no probe")
        }

        fn streaming_http_client(
            &self,
            _connect_timeout: Duration,
            _idle_timeout: Duration,
        ) -> Result<reqwest::Client, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Err("client build failed for the test".to_owned())
        }

        async fn user_agent(&self) -> Result<String, String> {
            unreachable!("the forward harness runs no probe")
        }
    }

    /// Blocks inside `streaming_http_client` until `release`, so a test can
    /// act while a session's client build is in flight.
    struct GateHost {
        entered: Arc<tokio::sync::Semaphore>,
        release: Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
        calls: Arc<AtomicUsize>,
    }

    impl GateHost {
        fn new() -> Arc<Self> {
            Arc::new(Self {
                entered: Arc::new(tokio::sync::Semaphore::new(0)),
                release: Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new())),
                calls: Arc::new(AtomicUsize::new(0)),
            })
        }

        fn release(&self) {
            let (lock, condvar) = &*self.release;
            let mut released = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            *released = true;
            condvar.notify_all();
        }
    }

    #[async_trait::async_trait]
    impl crate::ProviderHost for GateHost {
        fn http_client(&self, _timeout: Duration) -> Result<reqwest::Client, String> {
            unreachable!("the forward harness runs no probe")
        }

        fn streaming_http_client(
            &self,
            connect_timeout: Duration,
            idle_timeout: Duration,
        ) -> Result<reqwest::Client, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered.add_permits(1);
            let (lock, condvar) = &*self.release;
            let mut released = lock.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            while !*released {
                released =
                    condvar.wait(released).unwrap_or_else(std::sync::PoisonError::into_inner);
            }
            reqwest::Client::builder()
                .connect_timeout(connect_timeout)
                .read_timeout(idle_timeout)
                .build()
                .map_err(|e| e.to_string())
        }

        async fn user_agent(&self) -> Result<String, String> {
            unreachable!("the forward harness runs no probe")
        }
    }

    /// Stub upstream + gateway listener + one registered session whose
    /// account's upstream is the stub. The pool holds one account per
    /// provider, both with the stub as their upstream, so a test that
    /// asserts "no upstream request" is airtight whichever account a
    /// broken selection could have picked.
    async fn harness(chunk_delay: Duration) -> Harness {
        harness_with(
            chunk_delay,
            FORWARD_IDLE_TIMEOUT,
            FORWARD_FIRST_CONTENT_TIMEOUT,
            FORWARD_CONTENT_IDLE_TIMEOUT,
            StubBody::Complete,
        )
        .await
    }

    /// [`harness`] with the forward leg's per-read idle bound under the
    /// test's control, so a stalled upstream is reachable inside a test.
    async fn harness_with_idle_timeout(chunk_delay: Duration, idle_timeout: Duration) -> Harness {
        harness_with(
            chunk_delay,
            idle_timeout,
            FORWARD_FIRST_CONTENT_TIMEOUT,
            FORWARD_CONTENT_IDLE_TIMEOUT,
            StubBody::Complete,
        )
        .await
    }

    /// [`harness`] with the stub's body shape under the test's control,
    /// so an upstream that dies mid-response or only ever sends comments
    /// is reachable inside a test.
    async fn harness_with_body(chunk_delay: Duration, body: StubBody) -> Harness {
        harness_with(
            chunk_delay,
            FORWARD_IDLE_TIMEOUT,
            FORWARD_FIRST_CONTENT_TIMEOUT,
            FORWARD_CONTENT_IDLE_TIMEOUT,
            body,
        )
        .await
    }

    async fn harness_with(
        chunk_delay: Duration,
        idle_timeout: Duration,
        first_content_timeout: Duration,
        content_idle_timeout: Duration,
        body: StubBody,
    ) -> Harness {
        let script: ScriptHandle =
            Arc::new(parking_lot::Mutex::new(std::collections::VecDeque::new()));
        let generation: GenerationScript =
            Arc::new(parking_lot::Mutex::new(std::collections::VecDeque::new()));
        let requests = Arc::new(parking_lot::Mutex::new(Vec::new()));
        let upstream = Arc::new(RecordingUpstream {
            requests: Arc::clone(&requests),
            chunk_delay,
            body,
            script: Arc::clone(&script),
            generation: Arc::clone(&generation),
        });
        let stub_port = free_port().await;
        let stub_listener = GatewayListener::bind(stub_port).await.expect("stub bind");
        let stub_url = format!("http://127.0.0.1:{stub_port}");
        let upstream_url = stub_url.clone();
        let stub_handler: Arc<dyn RouteHandler> = upstream.clone();
        tokio::spawn(async move { stub_listener.run(stub_handler).await });

        let account_env = HashMap::from([
            ("ANTHROPIC_BASE_URL".to_owned(), stub_url.clone()),
            ("ANTHROPIC_AUTH_TOKEN".to_owned(), "real-openrouter-key".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), String::new()),
        ]);
        let anthropic_env = HashMap::from([
            ("ANTHROPIC_BASE_URL".to_owned(), stub_url.clone()),
            ("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), "real-oauth-token".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), String::new()),
        ]);
        let pool = Arc::new(crate::AccountPool::new(&[
            forge_primitives::account::LoadedAccount {
                display_name: "OpenRouter".to_owned(),
                provider: forge_primitives::account::Provider::Openrouter,
                base_url: None,
                models: vec!["glm-5.3-flash".to_owned()],
                model_aliases: std::collections::HashMap::new(),
                model_slugs: std::collections::HashMap::from([(
                    "glm-5.3-flash".to_owned(),
                    "zai-org/glm-5.3-flash".to_owned(),
                )]),
                env: account_env.clone(),
            },
            forge_primitives::account::LoadedAccount {
                display_name: "Anthropic".to_owned(),
                provider: forge_primitives::account::Provider::Anthropic,
                // The fixture is what the loader produces for an anthropic
                // account declaring a base_url: the flat field and the env
                // stamp both name the endpoint.
                base_url: Some(stub_url),
                models: vec!["claude-sonnet-5".to_owned(), "claude-opus-5".to_owned()],
                model_aliases: std::collections::HashMap::new(),
                model_slugs: std::collections::HashMap::new(),
                env: anthropic_env,
            },
        ]));
        let client = crate::ProviderHost::streaming_http_client(
            &TestHost { calls: None },
            FORWARD_CONNECT_TIMEOUT,
            idle_timeout,
        )
        .expect("the test host builds a client");
        let gateway = Arc::new(Gateway::with_stall_bounds(
            Arc::clone(&pool),
            client,
            first_content_timeout,
            content_idle_timeout,
        ));

        let listener_port = free_port().await;
        let listener = GatewayListener::bind(listener_port).await.expect("gateway bind");
        let listener_base = format!("http://127.0.0.1:{listener_port}");
        let client_url = format!("{listener_base}/Busytools/forge/session-1");
        let gateway_handler: Arc<dyn RouteHandler> = gateway.clone();
        tokio::spawn(async move { listener.run(gateway_handler).await });

        gateway.bindings.register(
            &Registration {
                org: "Busytools".to_owned(),
                project: "forge".to_owned(),
                session: "session-1".to_owned(),
                account: AccountKey("OpenRouter".to_owned()),
                provider: forge_primitives::account::Provider::Openrouter,
            },
            &listener_base,
            &account_env,
        );

        Harness { client_url, upstream_url, gateway, requests, script, generation }
    }

    /// A gateway whose forward clients come from the test host, with one
    /// registered session per name, pointing at the upstream.
    struct SessionHarness {
        gateway: Arc<Gateway>,
        listener_base: String,
        account_env: HashMap<String, String>,
    }

    /// Register one fixture session bound to the OpenRouter account.
    fn register_session(
        gateway: &Gateway,
        listener_base: &str,
        account_env: &HashMap<String, String>,
        session: &str,
    ) {
        gateway.bindings.register(
            &Registration {
                org: "Busytools".to_owned(),
                project: "forge".to_owned(),
                session: session.to_owned(),
                account: AccountKey("OpenRouter".to_owned()),
                provider: forge_primitives::account::Provider::Openrouter,
            },
            listener_base,
            account_env,
        );
    }

    async fn session_harness(
        upstream_url: &str,
        sessions: &[&str],
    ) -> (SessionHarness, Arc<AtomicUsize>) {
        let calls = Arc::new(AtomicUsize::new(0));
        let host = Arc::new(TestHost { calls: Some(Arc::clone(&calls)) });
        (session_harness_with_host(upstream_url, host, sessions).await, calls)
    }

    async fn session_harness_with_host(
        upstream_url: &str,
        host: Arc<dyn crate::ProviderHost>,
        sessions: &[&str],
    ) -> SessionHarness {
        let account_env = HashMap::from([
            ("ANTHROPIC_BASE_URL".to_owned(), upstream_url.to_owned()),
            ("ANTHROPIC_AUTH_TOKEN".to_owned(), "real-openrouter-key".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), String::new()),
        ]);
        let pool = Arc::new(crate::AccountPool::new(&[forge_primitives::account::LoadedAccount {
            display_name: "OpenRouter".to_owned(),
            provider: forge_primitives::account::Provider::Openrouter,
            base_url: None,
            models: vec!["glm-5.3-flash".to_owned()],
            model_aliases: std::collections::HashMap::new(),
            model_slugs: std::collections::HashMap::from([(
                "glm-5.3-flash".to_owned(),
                "zai-org/glm-5.3-flash".to_owned(),
            )]),
            env: account_env.clone(),
        }]));
        let shared = reqwest::Client::builder()
            .connect_timeout(FORWARD_CONNECT_TIMEOUT)
            .read_timeout(FORWARD_IDLE_TIMEOUT)
            .build()
            .expect("the shared forward client builds");
        let gateway = Arc::new(Gateway::new(Arc::clone(&pool), shared).with_session_clients(host));
        let listener_port = free_port().await;
        let listener = GatewayListener::bind(listener_port).await.expect("gateway bind");
        let listener_base = format!("http://127.0.0.1:{listener_port}");
        let gateway_handler: Arc<dyn RouteHandler> = gateway.clone();
        tokio::spawn(async move { listener.run(gateway_handler).await });
        for session in sessions {
            register_session(&gateway, &listener_base, &account_env, session);
        }
        SessionHarness { gateway, listener_base, account_env }
    }

    /// A CLI-shaped POST: the dummy credential in the auth variable's
    /// header form, a junk `x-api-key`, and the entitlement headers the
    /// real CLI emits - exactly what a launching env with
    /// `ANTHROPIC_API_KEY` set would produce.
    async fn post_as_cli(url: &str) -> reqwest::Response {
        // The harness session is bound to the OpenRouter account, so
        // the body carries a model that account declares: a model the
        // bound account does not declare is refused with 503 and the
        // binding stays.
        reqwest::Client::new()
            .post(url)
            .header(hyper::header::AUTHORIZATION, "Bearer forge-gateway-unused")
            .header("x-api-key", "junk-key")
            .header(CONTENT_TYPE, "application/json")
            .header("anthropic-beta", "oauth-2025-04-20,extended-cache-ttl-2025-04-11")
            .header("anthropic-version", "2023-06-01")
            .header("user-agent", "claude-code/2.1.263")
            .body(r#"{"model":"glm-5.3-flash","messages":[]}"#)
            .send()
            .await
            .expect("gateway responds")
    }

    #[tokio::test]
    async fn two_sessions_forward_over_separate_connections() {
        let stub = start_connection_stub().await;
        let (harness, calls) = session_harness(&stub.url, &["session-1", "session-2"]).await;
        for session in ["session-1", "session-2"] {
            let response = post_as_cli(&format!(
                "{}/Busytools/forge/{session}/v1/messages?beta=true",
                harness.listener_base
            ))
            .await;
            assert_eq!(response.status(), StatusCode::OK);
            let _ = response.bytes().await.expect("a complete response body");
        }
        assert_eq!(calls.load(Ordering::SeqCst), 2, "the host builds one client per session");
        assert_eq!(
            stub.connections.load(Ordering::SeqCst),
            2,
            "each client opens its own upstream connection",
        );
        assert_eq!(stub.requests.load(Ordering::SeqCst), 2, "each session forwarded once");
    }

    #[tokio::test]
    async fn a_session_reuses_its_client_across_requests() {
        let stub = start_connection_stub().await;
        let (harness, calls) = session_harness(&stub.url, &["session-1"]).await;
        let url =
            format!("{}/Busytools/forge/session-1/v1/messages?beta=true", harness.listener_base);
        let first = post_as_cli(&url).await;
        assert_eq!(first.status(), StatusCode::OK);
        let _ = first.bytes().await.expect("a complete response body");
        let second = post_as_cli(&url).await;
        assert_eq!(second.status(), StatusCode::OK);
        let _ = second.bytes().await.expect("a complete response body");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the host builds the client once");
        assert_eq!(
            stub.connections.load(Ordering::SeqCst),
            1,
            "both requests reuse one connection",
        );
        assert_eq!(stub.requests.load(Ordering::SeqCst), 2, "both requests reached the upstream");
    }

    /// A release forgets the session's forward client on either door: the
    /// next request builds a fresh client and opens a fresh connection.
    async fn a_release_drops_the_session_client(door: &str) {
        let stub = start_connection_stub().await;
        let (harness, calls) = session_harness(&stub.url, &["session-1"]).await;
        let url =
            format!("{}/Busytools/forge/session-1/v1/messages?beta=true", harness.listener_base);
        let first = post_as_cli(&url).await;
        assert_eq!(first.status(), StatusCode::OK, "{door}: the first request forwards");
        let _ = first.bytes().await.expect("a complete response body");
        match door {
            "close_session" => harness.gateway.close_session("Busytools", "forge", "session-1"),
            "unbind_session" => harness.gateway.unbind_session("Busytools", "forge", "session-1"),
            other => panic!("unknown release door: {other}"),
        }
        register_session(
            &harness.gateway,
            &harness.listener_base,
            &harness.account_env,
            "session-1",
        );
        let second = post_as_cli(&url).await;
        assert_eq!(second.status(), StatusCode::OK, "{door}: the second request forwards");
        let _ = second.bytes().await.expect("a complete response body");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            2,
            "{door}: the re-registered session builds a fresh client",
        );
        assert_eq!(
            stub.connections.load(Ordering::SeqCst),
            2,
            "{door}: the fresh client opens a fresh connection",
        );
    }

    #[tokio::test]
    async fn a_closed_session_drops_its_client() {
        a_release_drops_the_session_client("close_session").await;
    }

    #[tokio::test]
    async fn an_unbound_session_drops_its_client() {
        a_release_drops_the_session_client("unbind_session").await;
    }

    #[tokio::test]
    async fn a_release_during_the_client_build_does_not_cache_the_client() {
        let stub = start_connection_stub().await;
        let gate = GateHost::new();
        let host: Arc<dyn crate::ProviderHost> = gate.clone();
        let harness = session_harness_with_host(&stub.url, host, &["session-1"]).await;
        let url =
            format!("{}/Busytools/forge/session-1/v1/messages?beta=true", harness.listener_base);
        let post = tokio::spawn(async move { post_as_cli(&url).await });
        let _permit = gate.entered.acquire().await.expect("the client build started");
        harness.gateway.close_session("Busytools", "forge", "session-1");
        gate.release();
        let response = post.await.expect("the post task");
        assert_eq!(response.status(), StatusCode::OK);
        let _ = response.bytes().await.expect("a complete response body");
        assert!(
            !harness.gateway.has_session_client_for_test("Busytools", "forge", "session-1"),
            "a session released while its client built is not cached",
        );
        assert_eq!(gate.calls.load(Ordering::SeqCst), 1, "the host built the client once");
        assert_eq!(
            stub.requests.load(Ordering::SeqCst),
            1,
            "the in-flight request still forwarded",
        );
    }

    #[tokio::test]
    async fn an_unbound_sessions_first_request_caches_its_client() {
        let stub = start_connection_stub().await;
        let (harness, calls) = session_harness(&stub.url, &[]).await;
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["OpenRouter".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        harness
            .gateway
            .pool
            .set_loading(&AccountKey("OpenRouter".to_owned()), crate::LoadingState::Ready);
        let url =
            format!("{}/Busytools/forge/session-1/v1/messages?beta=true", harness.listener_base);
        let first = post_as_cli(&url).await;
        assert_eq!(first.status(), StatusCode::OK);
        let _ = first.bytes().await.expect("a complete response body");
        assert!(
            harness.gateway.has_session_client_for_test("Busytools", "forge", "session-1"),
            "an unbound session's first request caches its client",
        );
        let second = post_as_cli(&url).await;
        assert_eq!(second.status(), StatusCode::OK);
        let _ = second.bytes().await.expect("a complete response body");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the first request built the client once");
        assert_eq!(
            stub.connections.load(Ordering::SeqCst),
            1,
            "both requests share one connection",
        );
    }

    #[tokio::test]
    async fn the_generation_lookup_uses_the_session_client() {
        let stub = start_connection_stub_with(
            GENERATION_STUB_BODY,
            "x-generation-id: gen-1700000000-test\r\n",
        )
        .await;
        let (harness, calls) = session_harness(&stub.url, &["session-1"]).await;
        let url =
            format!("{}/Busytools/forge/session-1/v1/messages?beta=true", harness.listener_base);
        let response = post_as_cli(&url).await;
        assert_eq!(response.status(), StatusCode::OK);
        let _ = response.bytes().await.expect("a complete response body");
        tokio::time::timeout(Duration::from_secs(2), async {
            while stub.requests.load(Ordering::SeqCst) < 2 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the generation lookup reaches the upstream");
        assert_eq!(
            stub.requests.load(Ordering::SeqCst),
            2,
            "the request and its generation lookup",
        );
        assert_eq!(
            stub.connections.load(Ordering::SeqCst),
            1,
            "the lookup reuses the session client's connection: the shared client would open a second connection",
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "one session client was built");
    }

    #[tokio::test]
    async fn a_concurrent_same_session_build_at_the_cap_evicts_once() {
        let stub = start_connection_stub().await;
        let gate = GateHost::new();
        let host: Arc<dyn crate::ProviderHost> = gate.clone();
        let harness = session_harness_with_host(&stub.url, host, &["session-1"]).await;
        for i in 0..MAX_SESSION_CLIENTS {
            harness.gateway.seed_session_client_for_test(
                "Busytools",
                "forge",
                &format!("seeded-{i}"),
            );
        }
        let url =
            format!("{}/Busytools/forge/session-1/v1/messages?beta=true", harness.listener_base);
        let first = tokio::spawn({
            let url = url.clone();
            async move { post_as_cli(&url).await }
        });
        let second = tokio::spawn(async move { post_as_cli(&url).await });
        let _first_permit = gate.entered.acquire().await.expect("the first build started");
        let _second_permit = gate.entered.acquire().await.expect("the second build started");
        gate.release();
        let first = first.await.expect("the first post task");
        assert_eq!(first.status(), StatusCode::OK);
        let _ = first.bytes().await.expect("a complete response body");
        let second = second.await.expect("the second post task");
        assert_eq!(second.status(), StatusCode::OK);
        let _ = second.bytes().await.expect("a complete response body");
        assert!(
            harness.gateway.has_session_client_for_test("Busytools", "forge", "session-1"),
            "the session's client is in the map",
        );
        let seeded_remaining = (0..MAX_SESSION_CLIENTS)
            .filter(|i| {
                harness.gateway.has_session_client_for_test(
                    "Busytools",
                    "forge",
                    &format!("seeded-{i}"),
                )
            })
            .count();
        assert_eq!(
            seeded_remaining,
            MAX_SESSION_CLIENTS - 1,
            "the concurrent same-key insert evicts once, not twice",
        );
        assert_eq!(
            gate.calls.load(Ordering::SeqCst),
            2,
            "both racing first requests built a client",
        );
    }

    #[tokio::test]
    async fn a_respawn_to_a_new_session_drops_the_replaced_client() {
        let stub = start_connection_stub().await;
        let (harness, calls) = session_harness(&stub.url, &["session-1"]).await;
        let first_url =
            format!("{}/Busytools/forge/session-1/v1/messages?beta=true", harness.listener_base);
        let first = post_as_cli(&first_url).await;
        assert_eq!(first.status(), StatusCode::OK);
        let _ = first.bytes().await.expect("a complete response body");
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the first session built its client");
        let respawned = harness.gateway.respawn_binding(
            "Busytools",
            "forge",
            "session-2",
            "session-1",
            &AccountKey("OpenRouter".to_owned()),
            forge_primitives::account::Provider::Openrouter,
            &harness.listener_base,
            false,
        );
        assert!(respawned.is_some(), "the respawn binds the new session");
        let second_url =
            format!("{}/Busytools/forge/session-2/v1/messages?beta=true", harness.listener_base);
        let second = post_as_cli(&second_url).await;
        assert_eq!(second.status(), StatusCode::OK);
        let _ = second.bytes().await.expect("a complete response body");
        assert_eq!(calls.load(Ordering::SeqCst), 2, "the new session builds its own client");
        register_session(
            &harness.gateway,
            &harness.listener_base,
            &harness.account_env,
            "session-1",
        );
        let third = post_as_cli(&first_url).await;
        assert_eq!(third.status(), StatusCode::OK);
        let _ = third.bytes().await.expect("a complete response body");
        assert_eq!(
            calls.load(Ordering::SeqCst),
            3,
            "the replaced session builds a fresh client when re-registered",
        );
    }

    #[tokio::test]
    async fn the_session_client_map_evicts_at_its_cap() {
        use tracing_subscriber::layer::SubscriberExt;

        let stub = start_connection_stub().await;
        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);
        let (harness, calls) = session_harness(&stub.url, &["session-1"]).await;
        for i in 0..MAX_SESSION_CLIENTS {
            harness.gateway.seed_session_client_for_test(
                "Busytools",
                "forge",
                &format!("seeded-{i}"),
            );
        }
        let url =
            format!("{}/Busytools/forge/session-1/v1/messages?beta=true", harness.listener_base);
        let response = post_as_cli(&url).await;
        assert_eq!(response.status(), StatusCode::OK);
        let _ = response.bytes().await.expect("a complete response body");
        assert!(
            harness.gateway.has_session_client_for_test("Busytools", "forge", "session-1"),
            "the request's own client is in the map",
        );
        let seeded_remaining = (0..MAX_SESSION_CLIENTS)
            .filter(|i| {
                harness.gateway.has_session_client_for_test(
                    "Busytools",
                    "forge",
                    &format!("seeded-{i}"),
                )
            })
            .count();
        assert_eq!(
            seeded_remaining,
            MAX_SESSION_CLIENTS - 1,
            "the cap evicted exactly one seeded entry",
        );
        assert_eq!(calls.load(Ordering::SeqCst), 1, "the request built one client");
        let caught = caught.0.lock().expect("capture").clone();
        let evicted: Vec<_> = caught
            .iter()
            .filter(|(_, target, fields)| {
                *target == "forge_gateway::forward"
                    && fields.contains("event_name=\"gateway_forward_client_evicted\"")
            })
            .collect();
        assert_eq!(evicted.len(), 1, "one cap eviction emits one record: {caught:?}");
        let (level, _, fields) = evicted[0];
        assert_eq!(*level, tracing::Level::DEBUG, "the cap eviction is a debug record: {fields}");
        for needle in ["org=Busytools", "project=forge", "session=seeded-", "limit=512"] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    #[tokio::test]
    async fn a_session_client_build_failure_returns_502_with_its_cause() {
        use tracing_subscriber::layer::SubscriberExt;

        let stub = start_connection_stub().await;
        let fail_calls = Arc::new(AtomicUsize::new(0));
        let harness = session_harness_with_host(
            &stub.url,
            Arc::new(FailingHost { calls: Arc::clone(&fail_calls) }),
            &["session-1"],
        )
        .await;
        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);
        let url =
            format!("{}/Busytools/forge/session-1/v1/messages?beta=true", harness.listener_base);
        let first = post_as_cli(&url).await;
        assert_eq!(first.status(), StatusCode::BAD_GATEWAY);
        let first_body = first.text().await.expect("a 502 body");
        assert!(
            first_body.starts_with("upstream request failed: "),
            "the 502 body is unchanged: {first_body}",
        );
        assert!(
            first_body.contains("client build failed for the test"),
            "the 502 body carries the build failure: {first_body}",
        );
        let second = post_as_cli(&url).await;
        assert_eq!(second.status(), StatusCode::BAD_GATEWAY);
        let second_body = second.text().await.expect("a 502 body");
        assert!(
            second_body.contains("client build failed for the test"),
            "the second 502 body carries the build failure: {second_body}",
        );
        assert_eq!(
            stub.connections.load(Ordering::SeqCst),
            0,
            "a failed client build opens no upstream connection",
        );
        assert_eq!(
            stub.requests.load(Ordering::SeqCst),
            0,
            "a failed client build sends nothing upstream",
        );
        assert_eq!(
            fail_calls.load(Ordering::SeqCst),
            2,
            "a failed client build leaves no negative cache; the next request tries the host again",
        );
        let caught = caught.0.lock().expect("capture").clone();
        let ours: Vec<_> =
            caught.iter().filter(|(_, target, _)| *target == "forge_gateway::forward").collect();
        assert_eq!(ours.len(), 2, "each failed request emits one record: {caught:?}");
        for (level, _, fields) in &ours {
            assert_eq!(
                *level,
                tracing::Level::WARN,
                "the line claims forge's own problem: {fields}",
            );
            assert!(
                fields.contains("event_name=\"gateway_forward_client_failed\""),
                "the event name is on every record: {fields}",
            );
        }
        let (_, _, fields) = &ours[0];
        for needle in [
            "account=OpenRouter",
            "org=Busytools",
            "project=forge",
            "session=session-1",
            "model=glm-5.3-flash",
            &format!("upstream={}/v1/messages?beta=true", stub.url),
            "error=client build failed for the test",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
        for (_, _, fields) in &ours {
            assert!(
                !fields.contains("real-openrouter-key"),
                "the record must never carry the credential: {fields}",
            );
        }
    }

    #[tokio::test]
    async fn the_hello_probe_answers_404_and_never_reaches_the_upstream() {
        let harness = harness(Duration::ZERO).await;
        let response = reqwest::Client::new()
            .head(format!("{}/api/hello", harness.client_url))
            .send()
            .await
            .expect("gateway responds");
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        assert!(
            harness.requests.lock().is_empty(),
            "the connectivity probe must not construct an upstream request",
        );
    }

    #[tokio::test]
    async fn a_forwarded_message_carries_the_cli_headers_and_the_real_credential_only() {
        let harness = harness(Duration::ZERO).await;
        let response = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);

        let requests = harness.requests.lock();
        assert_eq!(requests.len(), 1, "exactly one upstream request");
        let recorded = &requests[0];
        assert_eq!(
            recorded.path_with_query, "/v1/messages?beta=true",
            "the API path forwards with its query"
        );
        assert_eq!(
            recorded.first("authorization"),
            Some("Bearer real-openrouter-key"),
            "the real credential rides the auth header",
        );
        assert_eq!(
            recorded.all("x-api-key"),
            Vec::<&str>::new(),
            "x-api-key is stripped, never forwarded",
        );
        assert!(!recorded.body.contains(DUMMY_CREDENTIAL), "the dummy never reaches the upstream");
        // The entitlement headers the spec's wire section rests on:
        // they forward verbatim or an OAuth forward loses its beta and
        // a versioned API loses its version.
        assert_eq!(
            recorded.first("anthropic-beta"),
            Some("oauth-2025-04-20,extended-cache-ttl-2025-04-11"),
            "anthropic-beta forwards verbatim",
        );
        assert_eq!(
            recorded.first("anthropic-version"),
            Some("2023-06-01"),
            "anthropic-version forwards verbatim",
        );
        assert_eq!(
            recorded.first("user-agent"),
            Some("claude-code/2.1.263"),
            "user-agent forwards verbatim",
        );
        assert_eq!(
            recorded.first("content-type"),
            Some("application/json"),
            "content-type forwards verbatim",
        );
    }

    #[tokio::test]
    async fn upstream_response_headers_reach_the_cli() {
        let harness = harness(Duration::ZERO).await;
        let response = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        // retry-after is the CLI's backoff input; the rate-limit set is
        // its window display. Dropping them degrades the client to
        // blind pacing.
        for (name, expected) in
            [("retry-after", "30"), ("anthropic-ratelimit-unified-status", "allowed")]
        {
            assert_eq!(
                response.headers().get(name).and_then(|v| v.to_str().ok()),
                Some(expected),
                "{name} must reach the CLI",
            );
        }
    }

    #[tokio::test]
    async fn an_unbound_session_selects_from_the_org_pin_and_binds() {
        let harness = harness(Duration::ZERO).await;
        // The harness registered session-1 → Openrouter. A ghost
        // session with no binding selects now: the model is
        // non-claude, so the first non-Anthropic account in walk order
        // wins, and the result is bound for the session's lifetime.
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["OpenRouter".to_owned(), "Stargate".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        // The harness pool's OpenRouter account defaults to Loading;
        // selection skips non-terminal accounts.
        harness
            .gateway
            .pool
            .set_loading(&AccountKey("OpenRouter".to_owned()), crate::LoadingState::Ready);

        let ghost_url = harness.client_url.replacen("session-1", "ghost", 1);
        let response = reqwest::Client::new()
            .post(format!("{ghost_url}/v1/messages?beta=true"))
            .header(CONTENT_TYPE, "application/json")
            .body(r#"{"model":"glm-5.3-flash","messages":[]}"#)
            .send()
            .await
            .expect("gateway responds");
        let status = response.status();
        let failure_body = response.text().await.expect("body");
        assert_eq!(status, StatusCode::OK, "selection serves the request: {failure_body}");
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "ghost"),
            Some(AccountKey("OpenRouter".to_owned())),
            "the selected account is bound for the session's lifetime",
        );
    }

    #[tokio::test]
    async fn an_unknown_org_is_a_loud_404_and_never_reaches_the_upstream() {
        let harness = harness(Duration::ZERO).await;
        let ghost_url = harness.client_url.replacen("/Busytools/", "/GhostOrg/", 1);
        let response = post_as_cli(&format!("{ghost_url}/v1/messages?beta=true")).await;
        assert_eq!(response.status(), StatusCode::NOT_FOUND);
        let body = response.text().await.expect("body");
        assert!(body.contains("GhostOrg"), "the failure names the unknown org, got: {body}");
        assert!(
            harness.requests.lock().is_empty(),
            "an unknown org must not construct an upstream request",
        );
    }

    #[tokio::test]
    async fn a_model_no_account_serves_is_a_loud_503_and_never_reaches_the_upstream() {
        let harness = harness(Duration::ZERO).await;
        // The pin's only account is Anthropic and that account is
        // Ready; a non-claude model has no eligible account in this
        // org. The refusal is the declared-model gate's, not a loading
        // state or an unknown name.
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["Anthropic".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        harness
            .gateway
            .pool
            .set_loading(&AccountKey("Anthropic".to_owned()), crate::LoadingState::Ready);

        let ghost_url = harness.client_url.replacen("session-1", "ghost", 1);
        let response = reqwest::Client::new()
            .post(format!("{ghost_url}/v1/messages?beta=true"))
            .header(CONTENT_TYPE, "application/json")
            .body(r#"{"model":"glm-5.3-flash","messages":[]}"#)
            .send()
            .await
            .expect("gateway responds");
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = response.text().await.expect("body");
        assert!(
            body.contains("glm-5.3-flash") && body.contains("Busytools"),
            "the failure names the model and the org, got: {body}",
        );
        assert!(
            harness.requests.lock().is_empty(),
            "an unselectable request must not construct an upstream request",
        );
    }

    #[tokio::test]
    async fn a_non_claude_model_in_a_non_anthropic_org_binds_and_forwards() {
        let harness = harness(Duration::ZERO).await;
        // Mirror of the refusal above: the org's one account is the
        // OpenRouter one, glm is in its declared models, so the same
        // route selects, binds, and forwards.
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["OpenRouter".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        harness
            .gateway
            .pool
            .set_loading(&AccountKey("OpenRouter".to_owned()), crate::LoadingState::Ready);

        let ghost_url = harness.client_url.replacen("session-1", "ghost", 1);
        let response = reqwest::Client::new()
            .post(format!("{ghost_url}/v1/messages?beta=true"))
            .header(CONTENT_TYPE, "application/json")
            .body(r#"{"model":"glm-5.3-flash","messages":[]}"#)
            .send()
            .await
            .expect("gateway responds");
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the model gate admits the model to a declaring account",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "ghost"),
            Some(AccountKey("OpenRouter".to_owned())),
            "the route binds what the declared-model gate admitted",
        );
        assert_eq!(
            harness.requests.lock().len(),
            1,
            "the forwarded request reached the bound account's upstream",
        );
    }

    #[tokio::test]
    async fn the_response_streams_while_the_upstream_is_still_sending() {
        use tracing_subscriber::layer::SubscriberExt;

        let harness = harness(Duration::from_millis(1000)).await;
        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);
        let started = Instant::now();
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;

        let first = response.chunk().await.expect("a body chunk").expect("chunk bytes");
        assert!(
            started.elapsed() < Duration::from_millis(800),
            "the first chunk arrives while the upstream is still streaming, not after it \
             finished; took {:?}",
            started.elapsed(),
        );
        assert!(!first.is_empty());

        // The tail arrives after the stub's gap, so the whole body
        // really was split across the stream.
        let second = response.chunk().await.expect("a second chunk").expect("chunk bytes");
        assert!(!second.is_empty());
        assert!(started.elapsed() >= Duration::from_millis(1000), "the tail respects the gap");
        let end = response.chunk().await.expect("the body ends cleanly");
        assert!(end.is_none(), "the stub's body completes rather than cutting");

        // A completed stream is not a failure: the other arm's record stays
        // silent, so a healthy turn's log is uninterrupted by this site.
        let caught = caught.0.lock().expect("capture").clone();
        assert!(
            caught.iter().all(|(_, target, _)| *target != "forge_gateway::forward"),
            "a healthy forward emits no failure record: {caught:?}",
        );
    }

    /// The connect bound is the tighter inner one, and that ordering is
    /// its whole reason for existing: it is what a host that never
    /// produces a first byte runs into, where the idle bound would hold
    /// the turn open far longer than a connect ever should.
    #[test]
    fn the_connect_bound_stays_well_under_the_idle_bound() {
        assert!(
            FORWARD_CONNECT_TIMEOUT <= FORWARD_IDLE_TIMEOUT / 10,
            "the connect bound is the tighter one; {FORWARD_CONNECT_TIMEOUT:?} against an idle \
             bound of {FORWARD_IDLE_TIMEOUT:?} lets a blackholed connect outlast the wedge the \
             leg is bounded to stop",
        );
    }

    /// The forward leg's client is the host's, and a host that bounds
    /// idle reads ends a wedged upstream: the CLI's turn is abandoned
    /// instead of held open until the upstream produces anything.
    #[tokio::test]
    async fn a_stalled_upstream_ends_the_forwarded_stream_at_the_hosts_idle_bound() {
        let harness =
            harness_with_idle_timeout(Duration::from_secs(5), Duration::from_millis(200)).await;
        let started = Instant::now();
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;

        let first = response.chunk().await.expect("a body chunk").expect("chunk bytes");
        assert!(!first.is_empty(), "the first chunk arrives while the upstream is healthy");

        let stalled = tokio::time::timeout(Duration::from_secs(8), response.chunk())
            .await
            .expect("the idle bound ends the stream; an unbounded client never returns here");
        assert!(
            stalled.is_err(),
            "the stream is cut mid-body when the upstream goes quiet; got {stalled:?}",
        );
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the host's bound ended the stream, not the upstream's next chunk; took {:?}",
            started.elapsed(),
        );
    }

    /// Read a body to its end, answering the bytes read and whether the
    /// read was cut. A cut is what the CLI's retry path reacts to.
    async fn read_body(response: &mut reqwest::Response) -> (Vec<u8>, bool) {
        let mut bytes = Vec::new();
        loop {
            match response.chunk().await {
                Ok(Some(chunk)) => bytes.extend_from_slice(&chunk),
                Ok(None) => return (bytes, false),
                Err(_) => return (bytes, true),
            }
        }
    }

    /// Every `forge_gateway::forward` record the capture holds.
    fn forward_records(caught: &Caught) -> Vec<(tracing::Level, String)> {
        caught
            .0
            .lock()
            .expect("capture")
            .iter()
            .filter(|(_, target, _)| *target == "forge_gateway::forward")
            .map(|(level, _, fields)| (*level, fields.clone()))
            .collect()
    }

    /// One `name=value` field out of a captured record.
    fn field_u64(fields: &str, name: &str) -> u64 {
        let marker = format!("{name}=");
        fields
            .split(&marker)
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u64>().ok())
            .unwrap_or_else(|| panic!("{name} missing from {fields}"))
    }

    /// A test bound in whole milliseconds.
    fn bound_ms(bound: Duration) -> u64 {
        u64::try_from(bound.as_millis()).expect("a test bound fits in u64")
    }

    /// How much later than its configured bound a cut may land: the
    /// runner's scheduling jitter, plus one re-arm when a loaded machine
    /// spaced two polls further apart than the bound itself.
    const STALL_SLACK_MS: u64 = 2_000;

    /// The line this change exists for: an upstream that opens the
    /// response and then writes only SSE comment keepalives keeps the
    /// socket's per-read timer alive forever, so nothing else in the leg
    /// ever sees the stall. The first-content bound cuts it, logs once
    /// with the phase and the byte counts, and the CLI's body read sees a
    /// cut it retries. Two injected bounds prove the cut tracks the one
    /// it was configured with.
    #[tokio::test]
    async fn a_response_that_only_sends_comments_stalls_at_the_first_content_bound() {
        use tracing_subscriber::layer::SubscriberExt;

        for bound in [Duration::from_millis(200), Duration::from_millis(600)] {
            let harness = harness_with(
                Duration::from_millis(40),
                Duration::from_secs(10),
                bound,
                Duration::from_secs(10),
                StubBody::CommentsForever,
            )
            .await;
            let caught = Caught::default();
            let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
            let _guard = tracing::subscriber::set_default(subscriber);

            let mut response =
                post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
            assert_eq!(
                response.status(),
                StatusCode::OK,
                "the head reached the CLI before the stall",
            );

            let (_, cut) = tokio::time::timeout(Duration::from_secs(20), read_body(&mut response))
                .await
                .expect("the first-content bound ends the stream; a looser bound never returns");
            assert!(cut, "the stream is cut, not completed: comments are not an answer");

            let records = forward_records(&caught);
            assert_eq!(records.len(), 1, "one stall emits exactly one record: {records:?}");
            let (level, fields) = &records[0];
            assert_eq!(
                *level,
                tracing::Level::WARN,
                "the line claims forge's own problem: {fields}",
            );
            for needle in [
                "event_name=\"gateway_forward_stalled\"",
                "account=OpenRouter",
                "org=Busytools",
                "project=forge",
                "session=session-1",
                "model=glm-5.3-flash",
                &format!("upstream={}/v1/messages?beta=true", harness.upstream_url),
                "request_id=req-test",
                "status=200",
                "phase=\"first-content\"",
                "elapsed_ms=",
                "content_bytes=0",
                "keepalive_bytes=",
                "bytes_total=",
            ] {
                assert!(fields.contains(needle), "{needle} missing from {fields}");
            }
            assert!(
                !fields.contains("since_content_ms="),
                "first-content has no content to measure from: {fields}",
            );
            assert!(
                field_u64(fields, "keepalive_bytes") > 0,
                "the comments really did arrive: {fields}",
            );
            let elapsed = field_u64(fields, "elapsed_ms");
            assert!(
                elapsed >= bound_ms(bound),
                "a {bound:?} bound cuts no earlier than itself; got {elapsed}ms",
            );
            assert!(
                elapsed <= bound_ms(bound) + STALL_SLACK_MS,
                "a {bound:?} bound cuts no later than itself plus slack; got {elapsed}ms",
            );
            assert!(
                !fields.contains("real-openrouter-key"),
                "no credential in the record: {fields}",
            );
        }
    }

    /// The other shape: the upstream answered, then degraded to comments.
    /// Content had started, so the content-idle bound is what cuts it, and
    /// the record says content was seen. As above, two injected bounds
    /// prove the cut tracks the configured one.
    #[tokio::test]
    async fn a_response_that_degrades_to_comments_after_content_stalls_at_the_content_idle_bound() {
        use tracing_subscriber::layer::SubscriberExt;

        for bound in [Duration::from_millis(200), Duration::from_millis(600)] {
            let harness = harness_with(
                Duration::from_millis(40),
                Duration::from_secs(10),
                Duration::from_secs(10),
                bound,
                StubBody::ContentThenCommentsForever,
            )
            .await;
            let caught = Caught::default();
            let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
            let _guard = tracing::subscriber::set_default(subscriber);

            let mut response =
                post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
            assert_eq!(response.status(), StatusCode::OK);

            let (body, cut) =
                tokio::time::timeout(Duration::from_secs(20), read_body(&mut response))
                    .await
                    .expect("the content-idle bound ends the stream; a looser bound never returns");
            assert!(cut, "the stream is cut once content stops");
            assert!(
                body.starts_with(b"data: hello\n\n"),
                "the real content reached the CLI before the stall: {}",
                String::from_utf8_lossy(&body),
            );

            let records = forward_records(&caught);
            assert_eq!(records.len(), 1, "one stall emits exactly one record: {records:?}");
            let (level, fields) = &records[0];
            assert_eq!(
                *level,
                tracing::Level::WARN,
                "the line claims forge's own problem: {fields}",
            );
            for needle in [
                "event_name=\"gateway_forward_stalled\"",
                "account=OpenRouter",
                "phase=\"content-idle\"",
                "request_id=req-test",
                "status=200",
                "elapsed_ms=",
                "since_content_ms=",
                "keepalive_bytes=",
                "bytes_total=",
            ] {
                assert!(fields.contains(needle), "{needle} missing from {fields}");
            }
            assert!(field_u64(fields, "content_bytes") > 0, "content had started: {fields}");
            assert!(field_u64(fields, "keepalive_bytes") > 0, "comments followed: {fields}");
            let since_content = field_u64(fields, "since_content_ms");
            assert!(
                since_content >= bound_ms(bound),
                "a {bound:?} content-idle bound cuts no earlier than itself; got {since_content}ms",
            );
            assert!(
                since_content <= bound_ms(bound) + STALL_SLACK_MS,
                "a {bound:?} content-idle bound cuts no later than itself plus slack; got \
                 {since_content}ms",
            );
        }
    }

    /// CRLF framing is SSE too: the blank line that separates events is
    /// `\r\n`, and a tracker that reads the `\r` as content lets a
    /// comment-only CRLF stream refresh the content clock forever.
    #[tokio::test]
    async fn a_crlf_comment_only_response_stalls_at_the_first_content_bound() {
        use tracing_subscriber::layer::SubscriberExt;

        let harness = harness_with(
            Duration::from_millis(40),
            Duration::from_secs(10),
            Duration::from_millis(200),
            Duration::from_secs(10),
            StubBody::CommentsForeverCrlf,
        )
        .await;
        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);

        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);

        let (_, cut) = tokio::time::timeout(Duration::from_secs(20), read_body(&mut response))
            .await
            .expect("the first-content bound ends a CRLF comment-only stream");
        assert!(cut, "a CRLF comment-only stream is cut, not completed");

        let records = forward_records(&caught);
        assert_eq!(records.len(), 1, "one stall emits exactly one record: {records:?}");
        let (level, fields) = &records[0];
        assert_eq!(*level, tracing::Level::WARN, "the line claims forge's own problem: {fields}");
        assert!(fields.contains("phase=\"first-content\""), "wrong phase: {fields}");
        assert!(fields.contains("content_bytes=0"), "CRLF blanks are not content: {fields}");
        assert!(
            field_u64(fields, "keepalive_bytes") > 0,
            "the CRLF comments really did arrive: {fields}",
        );
    }

    /// The case only a timer can cut: the head arrives and then the
    /// upstream sends nothing at all. There is no chunk to check, so the
    /// poll race against the deadline is what ends the body.
    #[tokio::test]
    async fn a_silent_upstream_is_cut_by_the_first_content_bound() {
        use tracing_subscriber::layer::SubscriberExt;

        let harness = harness_with(
            Duration::from_millis(40),
            Duration::from_secs(10),
            Duration::from_millis(200),
            Duration::from_secs(10),
            StubBody::Silent,
        )
        .await;
        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);

        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);

        let (_, cut) = tokio::time::timeout(Duration::from_secs(20), read_body(&mut response))
            .await
            .expect("the first-content bound ends a silent stream");
        assert!(cut, "a silent stream is cut, not held open");

        let records = forward_records(&caught);
        assert_eq!(records.len(), 1, "one stall emits exactly one record: {records:?}");
        let (level, fields) = &records[0];
        assert_eq!(*level, tracing::Level::WARN, "the line claims forge's own problem: {fields}");
        assert!(fields.contains("phase=\"first-content\""), "wrong phase: {fields}");
        assert!(fields.contains("content_bytes=0"), "nothing was content: {fields}");
        assert!(fields.contains("keepalive_bytes=0"), "nothing was a keepalive: {fields}");
        let elapsed = field_u64(fields, "elapsed_ms");
        assert!(
            (200..=200 + STALL_SLACK_MS).contains(&elapsed),
            "the configured 200ms bound cuts; got {elapsed}ms",
        );
    }

    /// Comments between real deltas are keepalives, not a stall. The
    /// body outlives the first-content bound, so a tracker that misreads
    /// content as a keepalive cuts a healthy stream here, and the 1 s
    /// first-content grace keeps gate load off the ~80 ms first delta.
    #[tokio::test]
    async fn a_healthy_stream_with_interleaved_comments_completes_without_a_stall() {
        use tracing_subscriber::layer::SubscriberExt;

        let harness = harness_with(
            Duration::from_millis(40),
            Duration::from_secs(10),
            Duration::from_secs(1),
            Duration::from_millis(300),
            StubBody::HealthyWithComments,
        )
        .await;
        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);

        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);

        let (body, cut) = tokio::time::timeout(Duration::from_secs(10), read_body(&mut response))
            .await
            .expect("a healthy stream with comments completes");
        assert!(!cut, "comments between deltas are keepalives, not a stall");
        let mut expected = Vec::new();
        for _ in 0..20 {
            expected.extend_from_slice(b": keepalive\n");
            expected.extend_from_slice(b"data: delta\n\n");
        }
        assert_eq!(body, expected, "every byte, comments included, reaches the CLI unchanged");
        let records = forward_records(&caught);
        assert!(records.is_empty(), "a healthy stream emits no forward record: {records:?}");
    }

    /// Production-size bounds never cut a stream that keeps answering:
    /// a total deadline or an over-eager bound would fail here.
    #[tokio::test]
    async fn a_long_healthy_stream_completes_under_the_production_bounds() {
        use tracing_subscriber::layer::SubscriberExt;

        let harness = harness_with_body(Duration::from_millis(200), StubBody::LongHealthy).await;
        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);

        let started = Instant::now();
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);

        let (body, cut) = tokio::time::timeout(Duration::from_secs(10), read_body(&mut response))
            .await
            .expect("a long healthy stream completes");
        assert!(!cut, "a stream that keeps sending content is not stalled");
        assert_eq!(body, b"data: delta\n\n".repeat(8), "every delta reaches the CLI");
        assert!(
            started.elapsed() >= Duration::from_millis(1_500),
            "the stream really ran for its ~1.6 s; took {:?}",
            started.elapsed(),
        );
        let records = forward_records(&caught);
        assert!(records.is_empty(), "a long healthy stream emits no record: {records:?}");
    }

    /// A non-streaming body - an upstream's JSON error, say - carries no
    /// SSE framing at all. Its bytes are content, so the first-content
    /// bound must not fire on it. The body outlives that bound and its
    /// line is split across the gap, so a tracker that only counts `data:`
    /// lines would cut it.
    #[tokio::test]
    async fn a_plain_json_body_counts_as_content_and_is_not_stalled() {
        use tracing_subscriber::layer::SubscriberExt;

        let harness = harness_with(
            Duration::from_millis(300),
            Duration::from_secs(5),
            Duration::from_millis(200),
            Duration::from_secs(5),
            StubBody::PlainJson,
        )
        .await;
        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);

        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);

        let (body, cut) = tokio::time::timeout(Duration::from_secs(5), read_body(&mut response))
            .await
            .expect("the plain JSON body completes");
        assert!(!cut, "a plain JSON body is an answer, not a stall");
        assert_eq!(String::from_utf8_lossy(&body), r#"{"ok":true}"#);
        let records = forward_records(&caught);
        assert!(records.is_empty(), "a plain JSON body emits no stall record: {records:?}");
    }

    fn stall_context() -> StallContext {
        StallContext {
            account: "OpenRouter".to_owned(),
            org: "Busytools".to_owned(),
            project: "forge".to_owned(),
            session: "session-1".to_owned(),
            model: "glm-5.3-flash".to_owned(),
            upstream: "http://127.0.0.1:1/v1/messages".to_owned(),
            status: 200,
            request_id: "req-test".to_owned(),
            send_started: tokio::time::Instant::now(),
        }
    }

    /// Run one wrapper scenario against the `StalledStream`: optionally
    /// pause before the first poll and between the first and second, then
    /// check each expected chunk arrives and the body ends with no stall
    /// record.
    async fn assert_stream_not_stalled(
        case: &str,
        inner: Pin<Box<dyn Stream<Item = Result<Frame<Bytes>, BoxError>>>>,
        pre_poll_pause: Duration,
        between_pause: Duration,
        expected: &[&[u8]],
    ) {
        use tracing_subscriber::layer::SubscriberExt;

        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);

        let mut stream = StalledStream::new(
            inner,
            StallBounds {
                first_content: Duration::from_millis(100),
                content_idle: Duration::from_millis(100),
            },
            stall_context(),
        );
        if !pre_poll_pause.is_zero() {
            tokio::time::sleep(pre_poll_pause).await;
        }
        for (index, expected_chunk) in expected.iter().enumerate() {
            if index == 1 && !between_pause.is_zero() {
                tokio::time::sleep(between_pause).await;
            }
            let item = stream
                .next()
                .await
                .unwrap_or_else(|| panic!("{case}: expected chunk {index}"))
                .unwrap_or_else(|error| panic!("{case}: chunk {index} failed: {error}"));
            assert_eq!(
                item.data_ref().map(|data| &data[..]),
                Some(*expected_chunk),
                "{case}: chunk {index}",
            );
        }
        assert!(stream.next().await.is_none(), "{case}: the body completes");
        let records = forward_records(&caught);
        assert!(records.is_empty(), "{case}: a pause is not a stall: {records:?}");
    }

    fn keepalive_then_hello_body() -> Pin<Box<dyn Stream<Item = Result<Frame<Bytes>, BoxError>>>> {
        Box::pin(futures_util::stream::unfold(0usize, |step| async move {
            match step {
                0 => Some((
                    Ok::<Frame<Bytes>, BoxError>(Frame::data(Bytes::from_static(b": keepalive\n"))),
                    1,
                )),
                1 => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Some((
                        Ok::<Frame<Bytes>, BoxError>(Frame::data(Bytes::from_static(
                            b"data: hello\n\n",
                        ))),
                        2,
                    ))
                }
                _ => None,
            }
        }))
    }

    fn content_then_comment_body() -> Pin<Box<dyn Stream<Item = Result<Frame<Bytes>, BoxError>>>> {
        Box::pin(futures_util::stream::unfold(0usize, |step| async move {
            match step {
                0 => Some((
                    Ok::<Frame<Bytes>, BoxError>(Frame::data(Bytes::from_static(b"data: one\n\n"))),
                    1,
                )),
                1 => {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    Some((
                        Ok::<Frame<Bytes>, BoxError>(Frame::data(Bytes::from_static(
                            b": keepalive\n",
                        ))),
                        2,
                    ))
                }
                _ => None,
            }
        }))
    }

    /// A body that is simply not polled is not an upstream going silent:
    /// client backpressure, a sleeping machine or a wedged reader all
    /// stop the polls without stopping the upstream. The wrapper restarts
    /// its clock rather than cutting. Driven directly, because whether
    /// hyper stops polling a small body on a paused reader is its own
    /// buffering decision and would make a client-shaped test flaky.
    #[tokio::test]
    async fn a_body_that_is_not_polled_is_not_a_stalled_upstream() {
        // The keepalive, then a pause, then the content: the poll after
        // the pause finds the inner stream pending, which is where a
        // stale deadline would fire.
        assert_stream_not_stalled(
            "a body that was not polled is not a stall",
            keepalive_then_hello_body(),
            Duration::ZERO,
            Duration::from_millis(400),
            &[&b": keepalive\n"[..], &b"data: hello\n\n"[..]],
        )
        .await;

        // **The gap is the quantity, not the lateness.** A 120 ms pause
        // against a 100 ms bound resumes only 20 ms past the deadline, so a
        // re-arm keyed on lateness would leave the stale deadline to cut;
        // keyed on the gap it restarts and the content arrives.
        assert_stream_not_stalled(
            "a pause past the bound is not a stall",
            keepalive_then_hello_body(),
            Duration::ZERO,
            Duration::from_millis(120),
            &[&b": keepalive\n"[..], &b"data: hello\n\n"[..]],
        )
        .await;

        // The same gap rule holds after content starts: a pause is not the
        // upstream degrading to comments.
        assert_stream_not_stalled(
            "a pause after content is not a stall",
            content_then_comment_body(),
            Duration::ZERO,
            Duration::from_millis(120),
            &[&b"data: one\n\n"[..], &b": keepalive\n"[..]],
        )
        .await;

        // The first-content clock starts at the first body poll, so a first
        // poll arriving after the bound is not cut for the head's delay.
        let iter_body: Pin<Box<dyn Stream<Item = Result<Frame<Bytes>, BoxError>>>> =
            Box::pin(futures_util::stream::iter(vec![
                Ok::<Frame<Bytes>, BoxError>(Frame::data(Bytes::from_static(b": keepalive\n"))),
                Ok::<Frame<Bytes>, BoxError>(Frame::data(Bytes::from_static(b"data: x\n\n"))),
            ]));
        assert_stream_not_stalled(
            "the clock starts at the first poll",
            iter_body,
            Duration::from_millis(150),
            Duration::ZERO,
            &[&b": keepalive\n"[..], &b"data: x\n\n"[..]],
        )
        .await;
    }

    /// A flood of comments keeps the inner stream ready on every poll, so
    /// the timer is never polled; the deadline still has to cut.
    #[tokio::test]
    async fn a_flood_of_comments_cannot_outrun_the_deadline() {
        let inner = futures_util::stream::repeat_with(|| {
            Ok::<Frame<Bytes>, BoxError>(Frame::data(Bytes::from_static(b": keepalive\n")))
        });
        let mut stream = StalledStream::new(
            Box::pin(inner),
            StallBounds { first_content: Duration::ZERO, content_idle: Duration::ZERO },
            stall_context(),
        );
        let item = stream.next().await.expect("the stream yields the cut");
        assert!(item.is_err(), "the deadline cuts even while comments are always ready");
    }

    #[tokio::test]
    async fn the_fifth_429_rotates_the_binding_and_the_cooled_account_is_skipped() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["OpenRouter".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        for _ in 0..4 {
            harness
                .script
                .lock()
                .push_back((429, vec![("retry-after".to_owned(), "30".to_owned())]));
            let response =
                post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        }
        // Four transient 429s: retried in place, the binding holds.
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("OpenRouter".to_owned())),
            "transient 429s do not rotate",
        );
        harness.script.lock().push_back((429, vec![("retry-after".to_owned(), "30".to_owned())]));
        let response = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        // The streak fired: the binding is gone and the account cools,
        // so the CLI's retry cannot come back to it.
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the fifth 429 drops the binding",
        );
        let retry = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(
            retry.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "the cooled account is skipped and nothing else can serve the session",
        );
    }

    #[tokio::test]
    async fn a_rejected_unified_status_header_rotates_on_the_first_response() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["OpenRouter".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        harness.script.lock().push_back((
            StatusCode::PAYMENT_REQUIRED.as_u16(),
            vec![
                ("retry-after".to_owned(), "45".to_owned()),
                ("anthropic-ratelimit-unified-status".to_owned(), "rejected".to_owned()),
            ],
        ));
        let response = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "proven exhaustion drops the binding without waiting for a streak",
        );
        let retry = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(retry.status(), StatusCode::SERVICE_UNAVAILABLE);
    }

    /// The spec scopes the header trigger to `rejected` "on the failing
    /// response" (spec, Rotation), so a 200 carrying it cools nothing.
    /// The overage arm is the one that bites: an account not paying for
    /// overage reports `overage-status: rejected` on every response it
    /// sends, successful ones included.
    #[tokio::test]
    async fn a_success_carrying_rejected_cools_nothing() {
        for header in
            ["anthropic-ratelimit-unified-status", "anthropic-ratelimit-unified-overage-status"]
        {
            let harness = harness(Duration::ZERO).await;
            harness.script.lock().push_back((
                StatusCode::OK.as_u16(),
                vec![(header.to_owned(), "rejected".to_owned())],
            ));
            let response =
                post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
            assert_eq!(response.status(), StatusCode::OK, "the status streams back untouched");
            assert_eq!(
                harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
                Some(AccountKey("OpenRouter".to_owned())),
                "{header}: a success is not a failing response, so the binding survives",
            );
            assert!(
                !harness
                    .gateway
                    .rotation
                    .lock()
                    .is_cooling_down(&AccountKey("OpenRouter".to_owned()), SystemTime::now()),
                "{header}: a success must not start a cooldown",
            );
        }
    }

    /// A rejected FAILING response is not a success: it rotates without
    /// clearing the streak on its way past. `retry-after: 0` reads as no
    /// reset time and a zero no-reset cooldown cools the account to the
    /// instant, so the rotated account is selectable again at once and
    /// the streak alone decides whether the next 429 is the fifth.
    #[tokio::test]
    async fn a_rejected_failing_response_does_not_clear_the_429_streak() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["OpenRouter".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        harness
            .gateway
            .pool
            .set_loading(&AccountKey("OpenRouter".to_owned()), crate::LoadingState::Ready);
        harness.gateway.set_rotation_numbers(crate::rotation::RotationNumbers {
            no_reset_cooldown: Duration::ZERO,
            ..Default::default()
        });
        for _ in 0..4 {
            harness
                .script
                .lock()
                .push_back((429, vec![("retry-after".to_owned(), "30".to_owned())]));
            let response =
                post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
            assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS, "the streak is counting");
        }
        harness.script.lock().push_back((
            StatusCode::PAYMENT_REQUIRED.as_u16(),
            vec![
                ("anthropic-ratelimit-unified-status".to_owned(), "rejected".to_owned()),
                ("retry-after".to_owned(), "0".to_owned()),
            ],
        ));
        post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the 402's rejected header rotated the binding, not a streak",
        );
        harness.script.lock().push_back((429, vec![("retry-after".to_owned(), "30".to_owned())]));
        let fifth = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(
            fifth.status(),
            StatusCode::TOO_MANY_REQUESTS,
            "the fifth 429 reached the upstream, so the binding below is the streak's verdict",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the rejection left the four 429s standing, so this one is the fifth",
        );
    }

    /// A 429 carrying the standing `-overage-status: rejected` rotates
    /// below the streak threshold: the header arm reads the status and a
    /// 429 is not a success. That is newer than pre-regression, where the
    /// 429 arm was exclusive, so it is pinned rather than fixed. The
    /// standing-state distinction (`-overage-disabled-reason: out_of_credits`)
    /// is the architectural option if it ever needs one.
    #[tokio::test]
    async fn a_429_carrying_the_standing_rejection_rotates_below_the_streak() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "OpenRouter");
        harness.script.lock().push_back((
            429,
            vec![("anthropic-ratelimit-unified-overage-status".to_owned(), "rejected".to_owned())],
        ));
        let response = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::TOO_MANY_REQUESTS);
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "one 429 is not a streak, so the header arm is what rotated it",
        );
    }

    /// The spec: "any success resets it". The success here carries the
    /// standing overage rejection, which is what an account not paying
    /// for overage sends on every response, so the reset has to survive
    /// that header to be reachable at all.
    #[tokio::test]
    async fn a_success_carrying_rejected_resets_the_429_streak() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "OpenRouter");
        for _ in 0..4 {
            harness
                .script
                .lock()
                .push_back((429, vec![("retry-after".to_owned(), "30".to_owned())]));
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        }
        // The healthy response lands between the streaks.
        harness.script.lock().push_back((
            StatusCode::OK.as_u16(),
            vec![("anthropic-ratelimit-unified-overage-status".to_owned(), "rejected".to_owned())],
        ));
        let response = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        harness.script.lock().push_back((429, vec![("retry-after".to_owned(), "30".to_owned())]));
        post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("OpenRouter".to_owned())),
            "the streak counts consecutive 429s; one after a success does not rotate",
        );
    }

    #[tokio::test]
    async fn a_rate_limit_report_cools_the_bound_account_until_the_reset() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["OpenRouter".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        let reset = std::time::SystemTime::now() + Duration::from_secs(120);
        let reset_secs = reset
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .expect("future reset")
            .as_secs();
        harness.gateway.report_rate_limit("Busytools", "forge", "session-1", Some(reset_secs));
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the report drops the binding",
        );
        let retry = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(
            retry.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "the account is cooling until the frame's reset time",
        );
        // An unbound session has nothing to rotate and must not panic.
        harness.gateway.report_rate_limit("Busytools", "forge", "ghost", None);
    }

    /// A respawn bind refuses an account that started cooling when
    /// availability is required, leaving both bindings untouched; with
    /// availability not required it binds the cooling account and moves
    /// the replacement's id.
    #[tokio::test]
    async fn respawn_binding_refuses_a_cooling_account_when_availability_is_required() {
        let harness = harness(Duration::ZERO).await;
        let reset = std::time::SystemTime::now() + Duration::from_secs(3600);
        let reset_secs = reset
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .expect("future reset")
            .as_secs();
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "cool-openrouter",
                AccountKey("OpenRouter".to_owned()),
            ),
            "the helper segment binds OpenRouter",
        );
        harness.gateway.report_rate_limit(
            "Busytools",
            "forge",
            "cool-openrouter",
            Some(reset_secs),
        );
        assert!(
            harness.gateway.is_cooling(&AccountKey("OpenRouter".to_owned())),
            "precondition: OpenRouter is cooling",
        );
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "old-id",
                AccountKey("OpenRouter".to_owned()),
            ),
            "the candidate's live segment binds OpenRouter",
        );
        let listener_base = "http://127.0.0.1:9";

        let refused = harness.gateway.respawn_binding(
            "Busytools",
            "forge",
            "new-id",
            "old-id",
            &AccountKey("OpenRouter".to_owned()),
            forge_primitives::account::Provider::Openrouter,
            listener_base,
            true,
        );
        assert!(refused.is_none(), "a cooling account is refused when availability is required");
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "old-id"),
            Some(AccountKey("OpenRouter".to_owned())),
            "the refusal leaves the replaced segment bound",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "new-id"),
            None,
            "the refusal leaves the new segment unbound",
        );

        let overrides = harness
            .gateway
            .respawn_binding(
                "Busytools",
                "forge",
                "new-id",
                "old-id",
                &AccountKey("OpenRouter".to_owned()),
                forge_primitives::account::Provider::Openrouter,
                listener_base,
                false,
            )
            .expect("a cooling account binds when availability is not required");
        let expected_base = format!("{listener_base}/Busytools/forge/new-id");
        assert_eq!(
            overrides.get("ANTHROPIC_BASE_URL").map(String::as_str),
            Some(expected_base.as_str()),
            "the base URL names the listener and the three routing segments",
        );
        assert_eq!(
            overrides.get("ANTHROPIC_AUTH_TOKEN").map(String::as_str),
            Some(crate::binding::DUMMY_CREDENTIAL),
            "the child holds the dummy credential",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "new-id"),
            Some(AccountKey("OpenRouter".to_owned())),
            "the bind moves the new segment to the chosen account",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "old-id"),
            None,
            "the replaced segment is dropped",
        );
    }

    #[tokio::test]
    async fn a_probe_report_cools_the_account_and_unbinds_every_session_on_it() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["OpenRouter".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        // A second session on the same account, plus the harness's own.
        harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "session-2",
            AccountKey("OpenRouter".to_owned()),
        );
        let reset = std::time::SystemTime::now() + Duration::from_secs(300);
        let reset_secs = reset
            .duration_since(std::time::SystemTime::UNIX_EPOCH)
            .expect("future reset")
            .as_secs();
        harness.gateway.report_probe_limit(&AccountKey("OpenRouter".to_owned()), Some(reset_secs));
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the probe's verdict rotates every session on the account",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-2"),
            None,
            "the probe's verdict rotates every session on the account",
        );
        let retry = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(
            retry.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "the cooled account cannot be re-selected until its reset",
        );
    }

    /// A usage snapshot with the five-hour window at the cap and a
    /// reset ahead: the probe-proven exhaustion shape.
    fn saturated_usage(reset_in: Duration) -> forge_primitives::usage::UsageSnapshot {
        forge_primitives::usage::UsageSnapshot {
            source: forge_primitives::usage::UsageSourceKind::Oauth,
            fetched_at: std::time::SystemTime::UNIX_EPOCH,
            five_hour: Some(forge_primitives::usage::UsageWindow {
                utilization: 100.0,
                resets_at: Some(SystemTime::now() + reset_in),
                reset_description: None,
                status: None,
            }),
            seven_day: None,
            seven_day_opus: None,
            seven_day_sonnet: None,
            extra_usage: None,
            spend: None,
            balance: None,
        }
    }

    async fn post_model(url: &str, model: &str) -> reqwest::Response {
        reqwest::Client::new()
            .post(format!("{url}/v1/messages?beta=true"))
            .header(CONTENT_TYPE, "application/json")
            .body(format!(r#"{{"model":"{model}","messages":[]}}"#))
            .send()
            .await
            .expect("gateway responds")
    }

    fn pin_only(harness: &Harness, account: &str) {
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec![account.to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
    }

    /// Replace the pool with one Anthropic account per `(name, models)`
    /// entry, each declaring those models and pointed at the harness
    /// stub. A test marks the accounts it needs Ready.
    fn replace_with_model_accounts(harness: &Harness, accounts: &[(&str, &[&str])]) {
        let specs: Vec<forge_primitives::account::LoadedAccount> = accounts
            .iter()
            .map(|(name, models)| forge_primitives::account::LoadedAccount {
                display_name: (*name).to_owned(),
                provider: forge_primitives::account::Provider::Anthropic,
                base_url: Some(harness.upstream_url.clone()),
                models: models.iter().map(|model| (*model).to_owned()).collect(),
                model_aliases: std::collections::HashMap::new(),
                model_slugs: std::collections::HashMap::new(),
                env: HashMap::from([
                    ("ANTHROPIC_BASE_URL".to_owned(), harness.upstream_url.clone()),
                    ("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), format!("{name}-token")),
                    ("ANTHROPIC_API_KEY".to_owned(), String::new()),
                ]),
            })
            .collect();
        harness.gateway.pool.replace_accounts(&specs);
    }

    /// Publish one org pin for `Busytools`.
    fn set_pin(harness: &Harness, accounts: &[&str], fallback_accounts: &[&str]) {
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: accounts.iter().map(|name| (*name).to_owned()).collect(),
                fallback_accounts: fallback_accounts
                    .iter()
                    .map(|name| (*name).to_owned())
                    .collect(),
            },
        )]);
    }

    fn mark_ready(harness: &Harness, names: &[&str]) {
        for name in names {
            harness
                .gateway
                .pool
                .set_loading(&AccountKey((*name).to_owned()), crate::LoadingState::Ready);
        }
    }

    fn seconds_from_now(seconds: u64) -> u64 {
        SystemTime::now()
            .checked_add(Duration::from_secs(seconds))
            .expect("a future instant")
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("a unix instant")
            .as_secs()
    }

    /// Replace the pool with one OpenRouter account declaring
    /// `glm-5.3-flash` and aliasing `glm-flash`, pointed at the harness
    /// stub, optionally carrying the declared name's upstream slug.
    fn replace_with_aliased_account(harness: &Harness, with_slug: bool) {
        let model_slugs = if with_slug {
            std::collections::HashMap::from([(
                "glm-5.3-flash".to_owned(),
                "zai-org/glm-5.3-flash".to_owned(),
            )])
        } else {
            std::collections::HashMap::new()
        };
        harness.gateway.pool.replace_accounts(&[forge_primitives::account::LoadedAccount {
            display_name: "OpenRouter".to_owned(),
            provider: forge_primitives::account::Provider::Openrouter,
            base_url: None,
            models: vec!["glm-5.3-flash".to_owned()],
            model_aliases: std::collections::HashMap::from([(
                "glm-5.3-flash".to_owned(),
                vec!["glm-flash".to_owned()],
            )]),
            model_slugs,
            env: HashMap::from([
                ("ANTHROPIC_BASE_URL".to_owned(), harness.upstream_url.clone()),
                ("ANTHROPIC_AUTH_TOKEN".to_owned(), "real-openrouter-key".to_owned()),
            ]),
        }]);
    }

    /// The forward leg reads a native account's real credential from
    /// the account's own variable (credential_variable_for); the child's
    /// dummy in ANTHROPIC_AUTH_TOKEN is replaced with it upstream.
    #[tokio::test]
    async fn the_forward_leg_reads_a_native_accounts_credential_variable() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "Anthropic");
        harness
            .gateway
            .pool
            .set_loading(&AccountKey("Anthropic".to_owned()), crate::LoadingState::Ready);
        harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "session-1",
            AccountKey("Anthropic".to_owned()),
        );

        let response = post_model(&harness.client_url, "claude-sonnet-5").await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the credential is found in the account's own variable; reading the other one 503s",
        );
        let requests = harness.requests.lock();
        assert_eq!(
            requests[0].first("authorization"),
            Some("Bearer real-oauth-token"),
            "the real credential is read back out of the account's own variable",
        );
    }

    /// The account's declared slug replaces the canonical model name
    /// on the forwarded body - the upstream spelling is the account's
    /// business, invisible to the CLI.
    #[tokio::test]
    async fn a_declared_slug_replaces_the_canonical_model_upstream() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "OpenRouter");
        harness
            .gateway
            .pool
            .set_loading(&AccountKey("OpenRouter".to_owned()), crate::LoadingState::Ready);
        // Give the account a slug for the canonical model: the forward
        // must splice the slug in, not the name the CLI sent.
        harness.gateway.pool.set_model_slug(
            &AccountKey("OpenRouter".to_owned()),
            "glm-5.3-flash",
            "zai-org/glm-5.3-flash",
        );
        let ghost_url = harness.client_url.replacen("session-1", "ghost", 1);
        let response = post_model(&ghost_url, "glm-5.3-flash").await;
        assert_eq!(response.status(), StatusCode::OK);
        let recorded = harness.requests.lock().first().expect("the upstream saw a request").clone();
        // Parsed, not a substring: a re-introduced double-quote around
        // the value would satisfy a contains check and still be
        // invalid JSON (the exact bug this test guards).
        let body: serde_json::Value =
            serde_json::from_str(&recorded.body).expect("the forwarded body parses as JSON");
        assert_eq!(
            body.get("model").and_then(|m| m.as_str()),
            Some("zai-org/glm-5.3-flash"),
            "the forwarded body's model is exactly the upstream slug",
        );
    }

    /// The full five-key block lands in the forwarded body exactly, after
    /// the slug splice: the upstream body is the request plus the
    /// `provider` object in declaration order plus the account's upstream
    /// spelling. Optionality at the wire: a block that sets one key sends
    /// one key; **an empty block sends nothing** (the forward skips
    /// `"provider":{}`, byte-identical to a no-block forward).
    #[tokio::test]
    async fn a_model_provider_block_rides_the_openrouter_body() {
        let cases = [
            (
                "full five-key block",
                Some((
                    "glm-5.3-flash",
                    ProviderRouting {
                        sort: Some("price".to_owned()),
                        order: Some(vec!["deepinfra".to_owned()]),
                        quantizations: Some(vec!["fp8".to_owned()]),
                        allow_fallbacks: Some(false),
                        require_parameters: Some(true),
                    },
                )),
                r#"{"model":"zai-org/glm-5.3-flash","messages":[],"provider":{"sort":"price","order":["deepinfra"],"quantizations":["fp8"],"allow_fallbacks":false,"require_parameters":true}}"#,
                "the provider block is the model's own, spliced before the closing brace",
            ),
            (
                "single-key block",
                Some((
                    "glm-5.3-flash",
                    ProviderRouting {
                        quantizations: Some(vec!["fp8".to_owned()]),
                        ..ProviderRouting::default()
                    },
                )),
                r#"{"model":"zai-org/glm-5.3-flash","messages":[],"provider":{"quantizations":["fp8"]}}"#,
                "a one-key block sends exactly that key",
            ),
            (
                "empty block",
                Some(("glm-5.3-flash", ProviderRouting::default())),
                r#"{"model":"zai-org/glm-5.3-flash","messages":[]}"#,
                "an empty block splices no provider key",
            ),
            (
                "no block",
                None,
                r#"{"model":"zai-org/glm-5.3-flash","messages":[]}"#,
                "with no routing block the body carries no provider key",
            ),
        ];
        for (case, routing, expected, message) in cases {
            let harness = harness(Duration::ZERO).await;
            if let Some((model, routing)) = routing {
                harness.gateway.set_provider_routing(HashMap::from([(model.to_owned(), routing)]));
            }
            let response =
                post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
            assert_eq!(response.status(), StatusCode::OK, "{case}");
            let recorded =
                harness.requests.lock().first().expect("the upstream saw a request").clone();
            assert_eq!(recorded.body, expected, "{case}: {message}");
        }
    }

    /// A non-OpenRouter account never carries the object, even when a
    /// model block exists for the model it serves.
    #[tokio::test]
    async fn a_non_openrouter_binding_never_carries_a_provider_block() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.set_provider_routing(HashMap::from([(
            "claude-sonnet-5".to_owned(),
            ProviderRouting {
                quantizations: Some(vec!["fp8".to_owned()]),
                ..ProviderRouting::default()
            },
        )]));
        harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "session-1",
            AccountKey("Anthropic".to_owned()),
        );

        let response = post_model(&harness.client_url, "claude-sonnet-5").await;
        assert_eq!(response.status(), StatusCode::OK);
        let recorded = harness.requests.lock().first().expect("the upstream saw a request").clone();
        assert_eq!(
            recorded.body, r#"{"model":"claude-sonnet-5","messages":[]}"#,
            "an anthropic forward is byte-identical with a model block configured",
        );
    }

    /// An aliased request model resolves to the declared name before the
    /// routing lookup, so a table keyed by the declared name still
    /// applies, and the body's own spelling is left for the slug splice.
    #[tokio::test]
    async fn an_aliased_model_resolves_to_the_blocks_declared_name() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.pool.replace_accounts(&[forge_primitives::account::LoadedAccount {
            display_name: "OpenRouter".to_owned(),
            provider: forge_primitives::account::Provider::Openrouter,
            base_url: None,
            models: vec!["glm-5.3-flash".to_owned()],
            model_aliases: std::collections::HashMap::from([(
                "glm-5.3-flash".to_owned(),
                vec!["glm-flash".to_owned()],
            )]),
            model_slugs: std::collections::HashMap::new(),
            env: HashMap::from([
                ("ANTHROPIC_BASE_URL".to_owned(), harness.upstream_url.clone()),
                ("ANTHROPIC_AUTH_TOKEN".to_owned(), "real-openrouter-key".to_owned()),
            ]),
        }]);
        harness.gateway.set_provider_routing(HashMap::from([(
            "glm-5.3-flash".to_owned(),
            ProviderRouting {
                quantizations: Some(vec!["fp8".to_owned()]),
                ..ProviderRouting::default()
            },
        )]));

        let response = post_model(&harness.client_url, "glm-flash").await;
        assert_eq!(response.status(), StatusCode::OK);
        let recorded = harness.requests.lock().first().expect("the upstream saw a request").clone();
        assert_eq!(
            recorded.body,
            r#"{"model":"glm-flash","messages":[],"provider":{"quantizations":["fp8"]}}"#,
            "the alias resolves to the declared table and the body's own spelling is untouched",
        );
    }

    /// The routing lookup reads the request body's own spelling first:
    /// with blocks keyed by both the alias and the account's declared
    /// name, the body-spelling block is the one sent. The declared name
    /// is the fallback only when no body-spelling block exists, which the
    /// alias test above pins.
    #[tokio::test]
    async fn the_body_spelling_routing_block_wins_over_the_declared_name() {
        let harness = harness(Duration::ZERO).await;
        replace_with_aliased_account(&harness, false);
        harness.gateway.set_provider_routing(HashMap::from([
            (
                "glm-flash".to_owned(),
                ProviderRouting {
                    quantizations: Some(vec!["fp8".to_owned()]),
                    ..ProviderRouting::default()
                },
            ),
            (
                "glm-5.3-flash".to_owned(),
                ProviderRouting {
                    quantizations: Some(vec!["fp4".to_owned()]),
                    ..ProviderRouting::default()
                },
            ),
        ]));

        let response = post_model(&harness.client_url, "glm-flash").await;
        assert_eq!(response.status(), StatusCode::OK);
        let recorded = harness.requests.lock().first().expect("the upstream saw a request").clone();
        assert_eq!(
            recorded.body,
            r#"{"model":"glm-flash","messages":[],"provider":{"quantizations":["fp8"]}}"#,
            "the body-spelling block wins when both exist",
        );
    }

    /// A body already carrying a top-level provider key is refused with a
    /// 400, and the upstream never sees it.
    #[tokio::test]
    async fn a_body_already_carrying_provider_is_refused_before_any_upstream() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.set_provider_routing(HashMap::from([(
            "glm-5.3-flash".to_owned(),
            ProviderRouting {
                quantizations: Some(vec!["fp8".to_owned()]),
                ..ProviderRouting::default()
            },
        )]));

        let response = reqwest::Client::new()
            .post(format!("{}/v1/messages?beta=true", harness.client_url))
            .header(CONTENT_TYPE, "application/json")
            .body(r#"{"model":"glm-5.3-flash","messages":[],"provider":{"quantizations":["fp4"]}}"#)
            .send()
            .await
            .expect("gateway responds");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(
            harness.requests.lock().is_empty(),
            "a body the gateway cannot inject into never reaches the upstream",
        );
    }

    /// A body naming two top-level models is refused with a 400 and no
    /// upstream request: the routing gate reads one model while the
    /// upstream's own parser may take the other, so forwarding it would
    /// route on a name the gate never saw.
    #[tokio::test]
    async fn a_body_naming_two_models_is_refused_before_any_upstream() {
        let harness = harness(Duration::ZERO).await;
        let response = reqwest::Client::new()
            .post(format!("{}/v1/messages?beta=true", harness.client_url))
            .header(CONTENT_TYPE, "application/json")
            .body(r#"{"model":"glm-5.3-flash","messages":[],"model":"other-model"}"#)
            .send()
            .await
            .expect("gateway responds");
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        assert!(harness.requests.lock().is_empty(), "a two-model body never reaches the upstream");
    }

    /// The two-model refusal is a body-validity guard, not an OpenRouter
    /// one: it runs before account selection, so an Anthropic-bound
    /// session gets the same 400 and the upstream never sees the body.
    #[tokio::test]
    async fn an_anthropic_binding_refuses_a_two_model_body_before_any_upstream() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "session-1",
            AccountKey("Anthropic".to_owned()),
        );
        // Control: the binding is live and a well-formed body forwards,
        // so the 400 below cannot be the binding failing for another
        // reason.
        let ok = post_model(&harness.client_url, "claude-sonnet-5").await;
        assert_eq!(
            ok.status(),
            StatusCode::OK,
            "the Anthropic binding forwards a well-formed body"
        );
        assert_eq!(harness.requests.lock().len(), 1, "the control body reached the upstream");
        let response = reqwest::Client::new()
            .post(format!("{}/v1/messages?beta=true", harness.client_url))
            .header(CONTENT_TYPE, "application/json")
            .body(r#"{"model":"claude-sonnet-5","messages":[],"model":"claude-opus-5"}"#)
            .send()
            .await
            .expect("gateway responds");
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "an ambiguous body is refused on every provider",
        );
        assert_eq!(
            harness.requests.lock().len(),
            1,
            "the two-model body added no upstream request on an Anthropic binding",
        );
    }

    /// The escape refusal is a body-validity guard too: a top-level key
    /// the splice cannot decode is refused before account selection, so
    /// an Anthropic-bound session gets the 400 and forwards nothing.
    #[tokio::test]
    async fn an_anthropic_binding_refuses_an_escaped_top_level_key_before_any_upstream() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "session-1",
            AccountKey("Anthropic".to_owned()),
        );
        // Control: the binding is live and a well-formed body forwards.
        let ok = post_model(&harness.client_url, "claude-sonnet-5").await;
        assert_eq!(
            ok.status(),
            StatusCode::OK,
            "the Anthropic binding forwards a well-formed body"
        );
        assert_eq!(harness.requests.lock().len(), 1, "the control body reached the upstream");
        let backslash = char::from(92u8);
        let body =
            format!(r#"{{"model":"claude-sonnet-5","mod{backslash}u0065l":"x","messages":[]}}"#);
        let response = reqwest::Client::new()
            .post(format!("{}/v1/messages?beta=true", harness.client_url))
            .header(CONTENT_TYPE, "application/json")
            .body(body)
            .send()
            .await
            .expect("gateway responds");
        assert_eq!(
            response.status(),
            StatusCode::BAD_REQUEST,
            "a key carrying a declined escape is refused on every provider",
        );
        assert_eq!(
            harness.requests.lock().len(),
            1,
            "the undecodable-key body added no upstream request on an Anthropic binding",
        );
    }

    #[tokio::test]
    async fn the_budget_failure_names_the_accounts_tried_and_the_soonest_reset() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "OpenRouter");
        for _ in 0..5 {
            harness
                .script
                .lock()
                .push_back((429, vec![("retry-after".to_owned(), "30".to_owned())]));
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        }
        // The bound account rotated off on the streak; a fresh session
        // finds the whole walk cooling, which is budget exhaustion, not
        // a declared-model miss.
        let ghost_url = harness.client_url.replacen("session-1", "ghost", 1);
        let response = post_model(&ghost_url, "glm-5.3-flash").await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = response.text().await.expect("body");
        assert!(
            body.contains("tried 1 account(s)"),
            "the failure names how many exhausted accounts were tried, got: {body}",
        );
        assert!(
            body.contains("soonest reset in "),
            "the failure names the soonest reset, got: {body}",
        );
    }

    /// **The reset a budget failure names is the one this org is waiting
    /// on.** The walk emptied because the caller's own accounts are
    /// cooling, so another org's account clearing sooner is not a time
    /// its retry can land - and a cron deferral prints this value as a
    /// wall clock, which is what turns a global minimum into a wrong
    /// time rather than only an imprecise one.
    #[tokio::test]
    async fn the_budget_failure_names_this_orgs_soonest_reset_not_another_orgs() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.set_org_pins([
            (
                "Busytools".to_owned(),
                crate::selection::OrgPin {
                    accounts: vec!["OpenRouter".to_owned()],
                    fallback_accounts: Vec::new(),
                },
            ),
            (
                "Other".to_owned(),
                crate::selection::OrgPin {
                    accounts: vec!["Anthropic".to_owned()],
                    fallback_accounts: Vec::new(),
                },
            ),
        ]);
        let now_secs = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .expect("clock after the epoch")
            .as_secs();
        harness
            .gateway
            .report_probe_limit(&AccountKey("OpenRouter".to_owned()), Some(now_secs + 600));
        harness
            .gateway
            .report_probe_limit(&AccountKey("Anthropic".to_owned()), Some(now_secs + 30));

        let Err(failure) = harness.gateway.select_for("Busytools", "glm-5.3-flash") else {
            panic!("the org's only account is cooling");
        };
        let SelectFailure::BudgetExhausted { tried, org, model, reset_in } = failure else {
            panic!("a cooling walk is budget exhaustion, got {failure:?}");
        };
        assert_eq!((tried, org.as_str(), model.as_str()), (1, "Busytools", "glm-5.3-flash"));
        assert!(
            reset_in >= Duration::from_secs(590) && reset_in <= Duration::from_secs(600),
            "the reset is this org's account, not Other's sooner one: {reset_in:?}",
        );
    }

    #[tokio::test]
    async fn a_declared_model_miss_stays_a_declared_model_miss_with_an_unrelated_cooldown_live() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "Anthropic");
        harness
            .gateway
            .pool
            .set_loading(&AccountKey("Anthropic".to_owned()), crate::LoadingState::Ready);
        // An account OUTSIDE the walk is cooling; the walk itself holds
        // nothing cooling, so the walk emptied on the declared-model
        // gate and the failure must keep saying so.
        let reset = SystemTime::now() + Duration::from_secs(600);
        let reset_secs =
            reset.duration_since(SystemTime::UNIX_EPOCH).expect("future reset").as_secs();
        harness.gateway.report_probe_limit(&AccountKey("OpenRouter".to_owned()), Some(reset_secs));
        let ghost_url = harness.client_url.replacen("session-1", "ghost", 1);
        let response = post_model(&ghost_url, "glm-5.3-flash").await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = response.text().await.expect("body");
        assert!(
            body.contains("no account in org 'Busytools' serves model 'glm-5.3-flash'"),
            "a declared-model miss keeps the declared-model message even with an unrelated cooldown live, got: {body}",
        );
    }

    #[tokio::test]
    async fn a_zero_retry_after_falls_through_to_the_probe_reset() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "OpenRouter");
        // The account's own probe reports a reset an hour out; the
        // response carries no usable Retry-After.
        harness.gateway.pool.set_usage(
            &AccountKey("OpenRouter".to_owned()),
            saturated_usage(Duration::from_secs(3600)),
        );
        for _ in 0..5 {
            harness
                .script
                .lock()
                .push_back((429, vec![("retry-after".to_owned(), "0".to_owned())]));
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        }
        let ghost_url = harness.client_url.replacen("session-1", "ghost", 1);
        let response = post_model(&ghost_url, "glm-5.3-flash").await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = response.text().await.expect("body");
        assert!(
            body.contains("3599") || body.contains("3600"),
            "the cooldown holds until the probe's reset, not the 60s default, got: {body}",
        );
    }

    #[tokio::test]
    async fn a_rejected_overage_status_header_rotates_on_the_first_response() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "OpenRouter");
        harness.script.lock().push_back((
            StatusCode::PAYMENT_REQUIRED.as_u16(),
            vec![("anthropic-ratelimit-unified-overage-status".to_owned(), "rejected".to_owned())],
        ));
        let response = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::PAYMENT_REQUIRED);
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the overage arm is proven exhaustion, same as the unified arm",
        );
    }

    #[tokio::test]
    async fn a_zero_reset_in_a_rate_limit_report_still_cools_the_account() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "OpenRouter");
        harness.gateway.report_rate_limit("Busytools", "forge", "session-1", Some(0));
        let ghost_url = harness.client_url.replacen("session-1", "ghost", 1);
        let response = post_model(&ghost_url, "glm-5.3-flash").await;
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "a zero reset reads as absent, so the default cooldown still applies"
        );
    }

    /// A session bound to an account the file removed keeps forwarding on
    /// it: retirement is not unbinding.
    #[tokio::test]
    async fn a_removed_account_still_serves_its_bound_session() {
        let harness = harness(Duration::ZERO).await;
        harness.gateway.pool.replace_accounts(&[]);

        let response = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let requests = harness.requests.lock();
        assert_eq!(requests.len(), 1, "the removed account still forwards");
        assert_eq!(
            requests[0].first("authorization"),
            Some("Bearer real-openrouter-key"),
            "the retired account keeps the credential its session was bound with",
        );
    }

    /// A token re-minted for an account the file still holds reaches the
    /// session bound to it on its next request, so rotating a credential
    /// needs neither a restart nor a new session.
    #[tokio::test]
    async fn a_reminted_token_reaches_a_bound_session() {
        let harness = harness(Duration::ZERO).await;
        let rotated = HashMap::from([
            ("ANTHROPIC_BASE_URL".to_owned(), harness.upstream_url.clone()),
            ("ANTHROPIC_AUTH_TOKEN".to_owned(), "rotated-openrouter-key".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), String::new()),
        ]);
        harness.gateway.pool.replace_accounts(&[forge_primitives::account::LoadedAccount {
            display_name: "OpenRouter".to_owned(),
            provider: forge_primitives::account::Provider::Openrouter,
            base_url: None,
            models: vec!["glm-5.3-flash".to_owned()],
            model_aliases: std::collections::HashMap::new(),
            model_slugs: std::collections::HashMap::new(),
            env: rotated,
        }]);

        let response = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let requests = harness.requests.lock();
        assert_eq!(requests.len(), 1, "exactly one upstream request");
        assert_eq!(
            requests[0].first("authorization"),
            Some("Bearer rotated-openrouter-key"),
            "the re-minted token rides the next request on the bound session",
        );
    }

    #[tokio::test]
    async fn a_declared_model_change_keeps_the_bound_account() {
        let harness = harness(Duration::ZERO).await;
        let account = |name: &str, token: &str| forge_primitives::account::LoadedAccount {
            display_name: name.to_owned(),
            provider: forge_primitives::account::Provider::Anthropic,
            base_url: Some(harness.upstream_url.clone()),
            models: vec!["claude-sonnet-5".to_owned(), "claude-opus-5".to_owned()],
            model_aliases: std::collections::HashMap::new(),
            model_slugs: std::collections::HashMap::new(),
            env: HashMap::from([
                ("ANTHROPIC_BASE_URL".to_owned(), harness.upstream_url.clone()),
                ("CLAUDE_CODE_OAUTH_TOKEN".to_owned(), token.to_owned()),
                ("ANTHROPIC_API_KEY".to_owned(), String::new()),
            ]),
        };
        harness.gateway.pool.replace_accounts(&[
            account("First", "first-token"),
            account("Second", "second-token"),
        ]);
        for name in ["First", "Second"] {
            harness
                .gateway
                .pool
                .set_loading(&AccountKey(name.to_owned()), crate::LoadingState::Ready);
        }
        harness.gateway.set_org_pins([(
            "Busytools".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["First".to_owned(), "Second".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "session-1",
            AccountKey("Second".to_owned()),
        );
        // First is pinned ahead of the bound Second and both declare
        // claude-opus-5, so a re-select would pick First. The body asks
        // for claude-opus-5; the binding stays: a declared model change
        // keeps the bound account.
        let response = post_model(&harness.client_url, "claude-opus-5").await;
        assert_eq!(response.status(), StatusCode::OK);
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("Second".to_owned())),
            "the declared model change leaves the binding where it was",
        );
        let requests = harness.requests.lock();
        assert_eq!(requests.len(), 1, "the request was forwarded once");
        assert_eq!(
            requests[0].first("authorization"),
            Some("Bearer second-token"),
            "the forward rode the bound account, not the ahead-pinned one",
        );
    }

    /// A bound session asking for a model its account does not declare is
    /// refused loudly and nothing is forwarded: the bound account cannot
    /// serve the request, and a same-named model upstream must never be
    /// reached through it.
    #[tokio::test]
    async fn a_bound_forward_with_an_undeclared_model_refuses_loudly() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "OpenRouter");
        harness
            .gateway
            .pool
            .set_loading(&AccountKey("OpenRouter".to_owned()), crate::LoadingState::Ready);
        // session-1 is bound to OpenRouter, which declares only glm-5.3-flash.
        let response = post_model(&harness.client_url, "claude-sonnet-5").await;
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "an account that does not declare the requested model must not serve it",
        );
        let body = response.text().await.expect("body");
        assert!(
            body.contains("OpenRouter")
                && body.contains("session-1")
                && body.contains("claude-sonnet-5"),
            "the refusal names the bound account, session and requested model, got: {body}",
        );
        assert!(
            harness.requests.lock().is_empty(),
            "nothing reaches an upstream for a model the bound account does not declare",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("OpenRouter".to_owned())),
            "the refusal leaves the binding where it was",
        );
    }

    /// A `/model` switch to a model the bound account does not declare
    /// moves the binding to an account that declares it, so the CLI's
    /// validation request and every later turn reach the declaring
    /// account rather than the bound-model gate's 503.
    #[tokio::test]
    async fn a_model_rebind_moves_the_binding_to_a_declaring_account() {
        let harness = harness(Duration::ZERO).await;
        set_pin(&harness, &["OpenRouter", "Anthropic"], &[]);
        mark_ready(&harness, &["Anthropic"]);

        let outcome = harness.gateway.rebind_session_for_model(
            "Busytools",
            "forge",
            "session-1",
            "claude-opus-5",
        );
        assert_eq!(
            outcome,
            ModelRebind::Rebound {
                from: AccountKey("OpenRouter".to_owned()),
                to: AccountKey("Anthropic".to_owned()),
            },
            "a model only Anthropic declares moves the binding off OpenRouter",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("Anthropic".to_owned())),
            "the live segment is bound to the declaring account",
        );

        let response = post_model(&harness.client_url, "claude-opus-5").await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the forward naming the new model passes the bound-model gate",
        );
        let requests = harness.requests.lock();
        assert_eq!(requests.len(), 1, "the request reached one upstream");
        assert_eq!(
            requests[0].first("authorization"),
            Some("Bearer real-oauth-token"),
            "the forward rode Anthropic, the account that declares the model",
        );
    }

    #[tokio::test]
    async fn a_model_rebind_keeps_a_binding_that_declares_the_model() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(
            &harness,
            &[("Ahead", &["glm-5.3-flash"]), ("Bound", &["glm-5.3-flash"])],
        );
        mark_ready(&harness, &["Ahead", "Bound"]);
        set_pin(&harness, &["Ahead", "Bound"], &[]);
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "session-1",
                AccountKey("Bound".to_owned()),
            ),
            "the helper segment binds Bound",
        );

        let outcome = harness.gateway.rebind_session_for_model(
            "Busytools",
            "forge",
            "session-1",
            "glm-5.3-flash",
        );
        assert_eq!(
            outcome,
            ModelRebind::Kept,
            "a bound account that already declares the model keeps the session",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("Bound".to_owned())),
            "the declared model leaves the binding where it was even with Ahead pinned first",
        );
    }

    /// A retired account - one a reload removed - is not a rebind target
    /// even when it is the first declaring account in the org's walk.
    #[tokio::test]
    async fn a_retired_declarer_is_skipped_by_the_rebind_walk() {
        let harness = harness(Duration::ZERO).await;
        let accounts = [
            ("Bound", &["glm-5.3-flash"][..]),
            ("Retired", &["claude-opus-5"][..]),
            ("Active", &["claude-opus-5"][..]),
        ];
        replace_with_model_accounts(&harness, &accounts);
        replace_with_model_accounts(&harness, &[accounts[0], accounts[2]]);
        set_pin(&harness, &["Bound", "Retired", "Active"], &[]);
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "session-1",
                AccountKey("Bound".to_owned()),
            ),
            "the helper segment binds Bound",
        );

        let outcome = harness.gateway.rebind_session_for_model(
            "Busytools",
            "forge",
            "session-1",
            "claude-opus-5",
        );
        assert_eq!(
            outcome,
            ModelRebind::Rebound {
                from: AccountKey("Bound".to_owned()),
                to: AccountKey("Active".to_owned()),
            },
            "the first declaring account is skipped when it is retired",
        );
    }

    /// A retired declarer is skipped by the cooling fallback too, even
    /// when its cooldown ends before the active declarer's.
    #[tokio::test]
    async fn a_retired_cooling_declarer_is_skipped_by_the_rebind_walk() {
        let harness = harness(Duration::ZERO).await;
        let accounts = [
            ("Bound", &["glm-5.3-flash"][..]),
            ("Retired", &["claude-opus-5"][..]),
            ("Active", &["claude-opus-5"][..]),
        ];
        replace_with_model_accounts(&harness, &accounts);
        replace_with_model_accounts(&harness, &[accounts[0], accounts[2]]);
        set_pin(&harness, &["Bound", "Retired", "Active"], &[]);
        harness
            .gateway
            .report_probe_limit(&AccountKey("Retired".to_owned()), Some(seconds_from_now(300)));
        harness
            .gateway
            .report_probe_limit(&AccountKey("Active".to_owned()), Some(seconds_from_now(600)));
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "session-1",
                AccountKey("Bound".to_owned()),
            ),
            "the helper segment binds Bound",
        );

        let outcome = harness.gateway.rebind_session_for_model(
            "Busytools",
            "forge",
            "session-1",
            "claude-opus-5",
        );
        assert_eq!(
            outcome,
            ModelRebind::Rebound {
                from: AccountKey("Bound".to_owned()),
                to: AccountKey("Active".to_owned()),
            },
            "the retired cooling declarer is skipped even though it thaws first",
        );
    }

    /// When only a retired account declares the model, the switch has no
    /// target and the binding stays where it was.
    #[tokio::test]
    async fn a_retired_only_declarer_yields_no_declarer() {
        let harness = harness(Duration::ZERO).await;
        let accounts = [("Bound", &["glm-5.3-flash"][..]), ("Retired", &["claude-opus-5"][..])];
        replace_with_model_accounts(&harness, &accounts);
        replace_with_model_accounts(&harness, &accounts[..1]);
        set_pin(&harness, &["Bound", "Retired"], &[]);
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "session-1",
                AccountKey("Bound".to_owned()),
            ),
            "the helper segment binds Bound",
        );

        let outcome = harness.gateway.rebind_session_for_model(
            "Busytools",
            "forge",
            "session-1",
            "claude-opus-5",
        );
        assert_eq!(
            outcome,
            ModelRebind::NoDeclarer,
            "a retired account is not a declarer for selection",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("Bound".to_owned())),
            "the binding stays where it was",
        );
    }

    #[tokio::test]
    async fn a_model_rebind_with_no_declaring_account_keeps_the_binding() {
        let harness = harness(Duration::ZERO).await;
        set_pin(&harness, &["OpenRouter", "Anthropic"], &[]);
        mark_ready(&harness, &["OpenRouter", "Anthropic"]);

        let outcome = harness.gateway.rebind_session_for_model(
            "Busytools",
            "forge",
            "session-1",
            "ghost-model",
        );
        assert_eq!(outcome, ModelRebind::NoDeclarer, "no account in the org declares the model");
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("OpenRouter".to_owned())),
            "a model no account declares leaves the binding where it was",
        );
    }

    #[tokio::test]
    async fn a_model_rebind_falls_back_to_a_declaring_fallback_account() {
        let harness = harness(Duration::ZERO).await;
        set_pin(&harness, &["OpenRouter"], &["Anthropic"]);
        mark_ready(&harness, &["OpenRouter"]);

        let outcome = harness.gateway.rebind_session_for_model(
            "Busytools",
            "forge",
            "session-1",
            "claude-opus-5",
        );
        assert_eq!(
            outcome,
            ModelRebind::Rebound {
                from: AccountKey("OpenRouter".to_owned()),
                to: AccountKey("Anthropic".to_owned()),
            },
            "a fallback account that is still Loading still counts as a declarer",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("Anthropic".to_owned())),
            "the binding moves to the declaring fallback account",
        );
    }

    #[tokio::test]
    async fn a_model_rebind_moves_to_the_soonest_thawing_cooling_declarer() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(
            &harness,
            &[
                ("Bound", &["other-model"]),
                ("Slow", &["claude-opus-5"]),
                ("Fast", &["claude-opus-5"]),
            ],
        );
        mark_ready(&harness, &["Bound"]);
        set_pin(&harness, &["Bound", "Slow", "Fast"], &[]);
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "session-1",
                AccountKey("Bound".to_owned()),
            ),
            "the helper segment binds Bound",
        );
        harness
            .gateway
            .report_probe_limit(&AccountKey("Slow".to_owned()), Some(seconds_from_now(600)));
        harness
            .gateway
            .report_probe_limit(&AccountKey("Fast".to_owned()), Some(seconds_from_now(300)));

        let outcome = harness.gateway.rebind_session_for_model(
            "Busytools",
            "forge",
            "session-1",
            "claude-opus-5",
        );
        assert_eq!(
            outcome,
            ModelRebind::Rebound {
                from: AccountKey("Bound".to_owned()),
                to: AccountKey("Fast".to_owned()),
            },
            "only cooling accounts declare the model, so the soonest-thaw one serves the switch",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("Fast".to_owned())),
            "the binding moves to the soonest-thaw cooling account",
        );
    }

    /// No account in the org declares the model, so an open unbound
    /// segment stays unbound and there is no rollback to record.
    #[tokio::test]
    async fn an_unbound_model_rebind_with_no_declarer_stays_unbound() {
        let harness = harness(Duration::ZERO).await;
        let outcome = harness.gateway.rebind_session_for_model(
            "Busytools",
            "forge",
            "ghost",
            "claude-opus-5",
        );
        assert_eq!(
            outcome,
            ModelRebind::NoDeclarer,
            "an unbound session has nothing to bind when no account declares the model",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "ghost"),
            None,
            "an unbound session stays unbound",
        );
    }

    /// A `/model` switch on an open unbound segment binds a declarer at
    /// switch time, and a refused switch unbinds the segment again.
    #[tokio::test]
    async fn an_unbound_model_rebind_binds_a_declarer_and_a_refused_switch_unbinds_it() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(&harness, &[("A", &["m1"]), ("B", &["m2"])]);
        mark_ready(&harness, &["A", "B"]);
        set_pin(&harness, &["A", "B"], &[]);

        let outcome = harness.gateway.rebind_session_for_model("Busytools", "forge", "ghost", "m2");
        assert_eq!(
            outcome,
            ModelRebind::Bound { to: AccountKey("B".to_owned()) },
            "the open unbound segment binds an account declaring the model",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "ghost"),
            Some(AccountKey("B".to_owned())),
            "the unbound segment is bound to the declarer",
        );
        assert!(
            !harness.gateway.bindings.is_closed("Busytools", "forge", "ghost"),
            "binding an unbound segment leaves it open",
        );

        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "ghost", "m2"),
            Some(ModelRollback::Unbound { from: AccountKey("B".to_owned()) }),
            "the refused switch unbinds the segment it bound",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "ghost"),
            None,
            "the rolled-back segment is unbound again",
        );
        assert!(
            !harness.gateway.bindings.is_closed("Busytools", "forge", "ghost"),
            "the rollback leaves the segment open",
        );
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "ghost",
                AccountKey("A".to_owned()),
            ),
            "the open rolled-back segment accepts a fresh bind",
        );
    }

    /// A route that selects for a segment another writer bound in over
    /// keeps the live binding instead of overwriting it, and the
    /// bound-model gate then judges that account for the requested model.
    #[tokio::test]
    async fn a_stale_route_selection_serves_the_rebound_binding_and_gates_it() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(&harness, &[("A", &["m1"]), ("B", &["m2"])]);
        mark_ready(&harness, &["A", "B"]);
        set_pin(&harness, &["A", "B"], &[]);

        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "ghost", "m2"),
            ModelRebind::Bound { to: AccountKey("B".to_owned()) },
            "precondition: a switch bound B to the unbound segment",
        );
        let selected = harness
            .gateway
            .select_and_bind("Busytools", "forge", "ghost", "m1")
            .expect("the selection itself succeeds");
        assert_eq!(
            selected.account,
            AccountKey("B".to_owned()),
            "a stale route insert loses and serves the existing binding",
        );
        assert!(!selected.freshly_bound, "the existing binding is not this route's own insert");
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "ghost"),
            Some(AccountKey("B".to_owned())),
            "the CAS rebind's binding stays B",
        );

        let ghost_url = harness.client_url.replacen("session-1", "ghost", 1);
        let response = post_model(&ghost_url, "m1").await;
        assert_eq!(
            response.status(),
            StatusCode::SERVICE_UNAVAILABLE,
            "the bound-model gate refuses the old model on the rebound account",
        );
        let body = response.text().await.expect("body");
        assert!(
            body.contains('B') && body.contains("m1"),
            "the refusal names the bound account and model, got: {body}",
        );
        assert!(
            harness.requests.lock().is_empty(),
            "nothing reaches an upstream for a model the bound account does not declare",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "ghost"),
            Some(AccountKey("B".to_owned())),
            "the refusal leaves the rebound binding in place",
        );
    }

    /// A closed segment returns `Closed`, never the contended result, and
    /// stays unbound.
    #[tokio::test]
    async fn a_closed_segment_model_rebind_returns_closed() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(&harness, &[("A", &["m1"]), ("B", &["m2"])]);
        mark_ready(&harness, &["A", "B"]);
        set_pin(&harness, &["A", "B"], &[]);
        harness.gateway.bindings.close("Busytools", "forge", "ghost");

        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "ghost", "m2"),
            ModelRebind::Closed,
            "a closed segment cannot be bound or rebound",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "ghost"),
            None,
            "the closed segment stays unbound",
        );
        assert!(
            harness.gateway.bindings.is_closed("Busytools", "forge", "ghost"),
            "the closed tombstone stays",
        );
    }

    /// Concurrent writers that keep moving the binding exhaust the CAS
    /// attempts: the switch returns `Contended`, binds nothing else and
    /// records no rollback.
    #[tokio::test]
    async fn a_model_rebind_that_keeps_losing_the_cas_returns_contended() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(&harness, &[("A", &["m1"]), ("B", &["m2"]), ("C", &["m3"])]);
        mark_ready(&harness, &["A", "B", "C"]);
        set_pin(&harness, &["A", "B", "C"], &[]);
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "session-1",
                AccountKey("A".to_owned()),
            ),
            "the fixture binds A",
        );
        let toggle = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let gateway = Arc::downgrade(&harness.gateway);
        harness.gateway.set_rebind_attempt_hook_for_test(move || {
            let Some(gateway) = gateway.upgrade() else {
                return;
            };
            let previous = toggle.fetch_xor(true, std::sync::atomic::Ordering::Relaxed);
            let account =
                if previous { AccountKey("A".to_owned()) } else { AccountKey("C".to_owned()) };
            gateway.bindings.bind("Busytools", "forge", "session-1", account);
        });

        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m2"),
            ModelRebind::Contended,
            "a writer that moves the binding across every attempt yields Contended",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("A".to_owned())),
            "the contended switch leaves the competing writer's binding",
        );
        let key = ("Busytools".to_owned(), "forge".to_owned(), "session-1".to_owned());
        assert!(
            !harness.gateway.pending_model_rebinds.lock().contains_key(&key),
            "a contended switch records no pending rollback",
        );
        assert!(
            !harness.gateway.bindings.is_closed("Busytools", "forge", "session-1"),
            "the contended segment is open, not closed",
        );
    }

    /// A rolled-back model rebind leaves the old model passing the bound
    /// gate on the restored account.
    #[tokio::test]
    async fn a_rolled_back_rebind_passes_the_gate_on_the_old_model() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(
            &harness,
            &[("Bound", &["glm-5.3-flash"]), ("Other", &["claude-opus-5"])],
        );
        mark_ready(&harness, &["Bound", "Other"]);
        set_pin(&harness, &["Bound", "Other"], &[]);
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "session-1",
                AccountKey("Bound".to_owned()),
            ),
            "the helper segment binds Bound",
        );
        assert_eq!(
            harness.gateway.rebind_session_for_model(
                "Busytools",
                "forge",
                "session-1",
                "claude-opus-5",
            ),
            ModelRebind::Rebound {
                from: AccountKey("Bound".to_owned()),
                to: AccountKey("Other".to_owned()),
            },
            "the switch moves the binding to Other",
        );

        assert_eq!(
            harness.gateway.rollback_model_rebind(
                "Busytools",
                "forge",
                "session-1",
                "claude-opus-5"
            ),
            Some(ModelRollback::Restored {
                from: AccountKey("Other".to_owned()),
                to: AccountKey("Bound".to_owned()),
            }),
            "the failed switch restores the previous binding",
        );
        let response = post_model(&harness.client_url, "glm-5.3-flash").await;
        assert_eq!(
            response.status(),
            StatusCode::OK,
            "the forward naming the old model passes the bound-model gate on Bound",
        );
    }

    /// Bind `session-1` on A with A declaring m1, B declaring m2 and C
    /// declaring m3, all ready and pinned A then B then C.
    async fn chained_model_harness() -> Harness {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(&harness, &[("A", &["m1"]), ("B", &["m2"]), ("C", &["m3"])]);
        mark_ready(&harness, &["A", "B", "C"]);
        set_pin(&harness, &["A", "B", "C"], &[]);
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "session-1",
                AccountKey("A".to_owned()),
            ),
            "the fixture binds A",
        );
        harness
    }

    /// A same-model duplicate `/model` switch the binding already serves
    /// (`Kept`) keeps the pending rollback record, so a later failure
    /// still restores the account the first switch moved off.
    #[tokio::test]
    async fn a_same_model_kept_switch_keeps_the_pending_rollback() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(&harness, &[("A", &["m1"]), ("B", &["m2"])]);
        mark_ready(&harness, &["A", "B"]);
        set_pin(&harness, &["A", "B"], &[]);
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "session-1",
                AccountKey("A".to_owned()),
            ),
            "the fixture binds A",
        );
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m2"),
            ModelRebind::Rebound {
                from: AccountKey("A".to_owned()),
                to: AccountKey("B".to_owned()),
            },
            "the first switch moves A to B",
        );
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m2"),
            ModelRebind::Kept,
            "B declares m2, so the duplicate submit is Kept",
        );
        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "session-1", "m2"),
            Some(ModelRollback::Restored {
                from: AccountKey("B".to_owned()),
                to: AccountKey("A".to_owned()),
            }),
            "the kept duplicate did not drop the pending rollback",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("A".to_owned())),
            "the failure restores A",
        );
    }

    /// A different-model switch the binding already serves supersedes an
    /// earlier pending record, so a late failure for the earlier model
    /// does not roll the binding back.
    #[tokio::test]
    async fn a_different_model_kept_switch_drops_an_earlier_pending_rollback() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(&harness, &[("A", &["m1"]), ("B", &["m2", "m3"])]);
        mark_ready(&harness, &["A", "B"]);
        set_pin(&harness, &["A", "B"], &[]);
        assert!(
            harness.gateway.bindings.bind(
                "Busytools",
                "forge",
                "session-1",
                AccountKey("A".to_owned()),
            ),
            "the fixture binds A",
        );
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m2"),
            ModelRebind::Rebound {
                from: AccountKey("A".to_owned()),
                to: AccountKey("B".to_owned()),
            },
            "the first switch moves A to B",
        );
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m3"),
            ModelRebind::Kept,
            "B declares m3, so the switch is Kept and supersedes m2's record",
        );
        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "session-1", "m2"),
            None,
            "the superseded pending record no longer rolls anything back",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("B".to_owned())),
            "the superseded switch leaves B bound",
        );
    }

    /// Chained switches A->B (m2), B->C (m3) that fail newest first
    /// restore the first account.
    #[tokio::test]
    async fn chained_model_switches_fail_newest_first_and_restore_the_first_account() {
        let harness = chained_model_harness().await;
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m2"),
            ModelRebind::Rebound {
                from: AccountKey("A".to_owned()),
                to: AccountKey("B".to_owned()),
            },
        );
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m3"),
            ModelRebind::Rebound {
                from: AccountKey("B".to_owned()),
                to: AccountKey("C".to_owned()),
            },
        );
        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "session-1", "m3"),
            Some(ModelRollback::Restored {
                from: AccountKey("C".to_owned()),
                to: AccountKey("B".to_owned()),
            }),
            "the newest failure restores B",
        );
        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "session-1", "m2"),
            Some(ModelRollback::Restored {
                from: AccountKey("B".to_owned()),
                to: AccountKey("A".to_owned()),
            }),
            "the older failure then restores A",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("A".to_owned())),
            "both failures end on the first account",
        );
    }

    /// Chained switches A->B (m2), B->C (m3) that fail oldest first hand
    /// the failed switch's previous account to the newer in-flight one,
    /// and end on the first account once the newer one fails too.
    #[tokio::test]
    async fn chained_model_switches_fail_oldest_first_and_restore_the_first_account() {
        let harness = chained_model_harness().await;
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m2"),
            ModelRebind::Rebound {
                from: AccountKey("A".to_owned()),
                to: AccountKey("B".to_owned()),
            },
        );
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m3"),
            ModelRebind::Rebound {
                from: AccountKey("B".to_owned()),
                to: AccountKey("C".to_owned()),
            },
        );
        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "session-1", "m2"),
            None,
            "the older failure waits for the newer in-flight switch",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("C".to_owned())),
            "the binding keeps serving the newer switch",
        );
        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "session-1", "m3"),
            Some(ModelRollback::Restored {
                from: AccountKey("C".to_owned()),
                to: AccountKey("A".to_owned()),
            }),
            "the newer failure restores the account the older switch moved off",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("A".to_owned())),
            "both failures end on the first account",
        );
    }

    fn bare_gateway() -> Gateway {
        Gateway::with_stall_bounds(
            Arc::new(crate::AccountPool::empty_for_test()),
            reqwest::Client::new(),
            Duration::ZERO,
            Duration::ZERO,
        )
    }

    /// The three defensive caps on pending `/model` rollback records: a
    /// segment's stack stops at its per-segment cap, the segment cap
    /// evicts the oldest segment, and the global record cap trips before
    /// the segment cap, evicting the oldest record of the oldest segment
    /// rather than dropping the segment.
    #[tokio::test]
    async fn the_pending_rollback_caps_bound_a_segment_and_evict_the_oldest_globally() {
        enum CapBound {
            StackCap,
            SegmentEviction,
            RecordEviction,
        }
        for bound in [CapBound::StackCap, CapBound::SegmentEviction, CapBound::RecordEviction] {
            match bound {
                CapBound::StackCap => {
                    let harness = harness(Duration::ZERO).await;
                    let switches = MAX_PENDING_MODEL_REBINDS_PER_SEGMENT + 1;
                    let accounts: Vec<(String, Vec<String>)> = (0..=switches)
                        .map(|index| (format!("Chain{index}"), vec![format!("m{index}")]))
                        .collect();
                    let specs: Vec<forge_primitives::account::LoadedAccount> = accounts
                        .iter()
                        .map(|(name, models)| forge_primitives::account::LoadedAccount {
                            display_name: name.clone(),
                            provider: forge_primitives::account::Provider::Anthropic,
                            base_url: Some(harness.upstream_url.clone()),
                            models: models.clone(),
                            model_aliases: std::collections::HashMap::new(),
                            model_slugs: std::collections::HashMap::new(),
                            env: HashMap::new(),
                        })
                        .collect();
                    harness.gateway.pool.replace_accounts(&specs);
                    let names: Vec<&str> = accounts.iter().map(|(name, _)| name.as_str()).collect();
                    mark_ready(&harness, &names);
                    set_pin(&harness, &names, &[]);
                    assert!(
                        harness.gateway.bindings.bind(
                            "Busytools",
                            "forge",
                            "session-1",
                            AccountKey(accounts[0].0.clone()),
                        ),
                        "the fixture binds the first chain account",
                    );
                    for index in 1..=switches {
                        let model = format!("m{index}");
                        let outcome = harness.gateway.rebind_session_for_model(
                            "Busytools",
                            "forge",
                            "session-1",
                            &model,
                        );
                        assert_eq!(
                            outcome,
                            ModelRebind::Rebound {
                                from: AccountKey(accounts[index - 1].0.clone()),
                                to: AccountKey(accounts[index].0.clone()),
                            },
                            "switch {index} moves along the chain",
                        );
                    }
                    let key = ("Busytools".to_owned(), "forge".to_owned(), "session-1".to_owned());
                    let stack_len =
                        harness.gateway.pending_model_rebinds.lock().get(&key).map_or(0, Vec::len);
                    assert_eq!(
                        stack_len, MAX_PENDING_MODEL_REBINDS_PER_SEGMENT,
                        "the stack stops at its per-segment cap",
                    );
                    assert_eq!(
                        harness.gateway.rollback_model_rebind(
                            "Busytools",
                            "forge",
                            "session-1",
                            "m1"
                        ),
                        None,
                        "the oldest record was evicted, so a failure for it restores nothing",
                    );
                    let newest = format!("m{switches}");
                    assert_eq!(
                        harness.gateway.rollback_model_rebind(
                            "Busytools",
                            "forge",
                            "session-1",
                            &newest
                        ),
                        Some(ModelRollback::Restored {
                            from: AccountKey(accounts[switches].0.clone()),
                            to: AccountKey(accounts[switches - 1].0.clone()),
                        }),
                        "the newest record still rolls its switch back",
                    );
                }
                CapBound::SegmentEviction => {
                    let gateway = bare_gateway();
                    let pushes = MAX_PENDING_MODEL_REBIND_SEGMENTS + 1;
                    for index in 0..pushes {
                        gateway.push_pending_model_rebind(
                            (
                                "Busytools".to_owned(),
                                "forge".to_owned(),
                                format!("session-{index}"),
                            ),
                            "m",
                            Some(AccountKey("A".to_owned())),
                            AccountKey("B".to_owned()),
                        );
                    }
                    let pending = gateway.pending_model_rebinds.lock();
                    let segments = pending.len();
                    assert_eq!(
                        segments, MAX_PENDING_MODEL_REBIND_SEGMENTS,
                        "the map holds at most {MAX_PENDING_MODEL_REBIND_SEGMENTS} segments, got {segments}",
                    );
                    assert!(
                        !pending.contains_key(&(
                            "Busytools".to_owned(),
                            "forge".to_owned(),
                            "session-0".to_owned(),
                        )),
                        "the oldest segment was evicted",
                    );
                    assert!(
                        pending.contains_key(&(
                            "Busytools".to_owned(),
                            "forge".to_owned(),
                            format!("session-{}", pushes - 1),
                        )),
                        "the newest segment stays",
                    );
                }
                CapBound::RecordEviction => {
                    let gateway = bare_gateway();
                    for index in 0..MAX_PENDING_MODEL_REBIND_RECORDS {
                        gateway.push_pending_model_rebind(
                            (
                                "Busytools".to_owned(),
                                "forge".to_owned(),
                                format!(
                                    "session-{}",
                                    index / MAX_PENDING_MODEL_REBINDS_PER_SEGMENT
                                ),
                            ),
                            "m",
                            Some(AccountKey("A".to_owned())),
                            AccountKey("B".to_owned()),
                        );
                    }
                    let oldest =
                        ("Busytools".to_owned(), "forge".to_owned(), "session-0".to_owned());
                    {
                        let pending = gateway.pending_model_rebinds.lock();
                        let total: usize = pending.values().map(Vec::len).sum();
                        assert_eq!(
                            total, MAX_PENDING_MODEL_REBIND_RECORDS,
                            "precondition: the map holds exactly its record cap",
                        );
                        assert_eq!(
                            pending.get(&oldest).map(Vec::len),
                            Some(MAX_PENDING_MODEL_REBINDS_PER_SEGMENT),
                            "precondition: the oldest segment holds a full stack",
                        );
                    }
                    // One more record in a new segment crosses the record cap while
                    // the segment count stays under the segment cap.
                    let next_segment = MAX_PENDING_MODEL_REBIND_RECORDS
                        .div_ceil(MAX_PENDING_MODEL_REBINDS_PER_SEGMENT);
                    let newest = (
                        "Busytools".to_owned(),
                        "forge".to_owned(),
                        format!("session-{next_segment}"),
                    );
                    gateway.push_pending_model_rebind(
                        newest.clone(),
                        "m",
                        Some(AccountKey("A".to_owned())),
                        AccountKey("B".to_owned()),
                    );
                    let pending = gateway.pending_model_rebinds.lock();
                    let total: usize = pending.values().map(Vec::len).sum();
                    let segments = pending.len();
                    assert_eq!(
                        total, MAX_PENDING_MODEL_REBIND_RECORDS,
                        "the map holds at most {MAX_PENDING_MODEL_REBIND_RECORDS} records, got {total}",
                    );
                    assert_eq!(
                        segments,
                        next_segment + 1,
                        "the record cap tripped before the segment cap: {segments} segments",
                    );
                    let oldest_segment = pending.get(&oldest).expect("the oldest segment survives");
                    assert_eq!(
                        oldest_segment.len(),
                        MAX_PENDING_MODEL_REBINDS_PER_SEGMENT - 1,
                        "the oldest segment survives with its oldest record evicted",
                    );
                    assert_eq!(
                        oldest_segment.first().map(|record| record.sequence),
                        Some(1),
                        "the evicted record is the oldest one",
                    );
                    assert_eq!(
                        pending.get(&newest).map(Vec::len),
                        Some(1),
                        "the new segment keeps its one record",
                    );
                }
            }
        }
    }

    /// A cleared segment's pending stack is gone: a failure event for it
    /// restores nothing and leaves the binding where the rebind put it.
    #[tokio::test]
    async fn a_cleared_segment_failure_restores_nothing() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(&harness, &[("A", &["m1"]), ("B", &["m2"])]);
        mark_ready(&harness, &["A", "B"]);
        set_pin(&harness, &["A", "B"], &[]);
        assert!(harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "session-1",
            AccountKey("A".to_owned()),
        ));
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m2"),
            ModelRebind::Rebound {
                from: AccountKey("A".to_owned()),
                to: AccountKey("B".to_owned()),
            },
        );
        harness.gateway.clear_pending_model_rebind("Busytools", "forge", "session-1");
        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "session-1", "m2"),
            None,
            "a cleared segment's failure event restores nothing",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("B".to_owned())),
            "the binding stays where the rebind put it",
        );
    }

    /// A respawn clears the pending rollback for the replaced and new
    /// segments, so a fresh occupant lands with no inherited record.
    #[tokio::test]
    async fn a_respawn_clears_pending_model_rollbacks_for_its_segments() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(&harness, &[("A", &["m1"]), ("B", &["m2"])]);
        mark_ready(&harness, &["A", "B"]);
        set_pin(&harness, &["A", "B"], &[]);
        assert!(harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "old-session",
            AccountKey("A".to_owned()),
        ));
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "old-session", "m2"),
            ModelRebind::Rebound {
                from: AccountKey("A".to_owned()),
                to: AccountKey("B".to_owned()),
            },
        );
        assert!(
            harness
                .gateway
                .respawn_binding(
                    "Busytools",
                    "forge",
                    "new-session",
                    "old-session",
                    &AccountKey("B".to_owned()),
                    crate::Provider::Anthropic,
                    "http://127.0.0.1:8787",
                    false,
                )
                .is_some(),
            "the respawn binds the new segment",
        );
        let pending = harness.gateway.pending_model_rebinds.lock();
        assert!(
            !pending.contains_key(&(
                "Busytools".to_owned(),
                "forge".to_owned(),
                "old-session".to_owned(),
            )),
            "the replaced segment keeps no pending rollback",
        );
        assert!(
            !pending.contains_key(&(
                "Busytools".to_owned(),
                "forge".to_owned(),
                "new-session".to_owned(),
            )),
            "the new segment inherits none",
        );
        drop(pending);
        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "old-session", "m2"),
            None,
            "a late failure for the replaced segment restores nothing",
        );
        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "new-session", "m2"),
            None,
            "and neither does a failure naming the new segment",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "new-session"),
            Some(AccountKey("B".to_owned())),
            "the new segment stays bound to the respawn's account",
        );
    }

    /// A binding moved after a rebind is never overwritten by the
    /// rollback: the failed switch's restore is a compare-and-swap on the
    /// account the rebind moved to.
    #[tokio::test]
    async fn a_rollback_does_not_overwrite_a_binding_moved_after_the_rebind() {
        let harness = harness(Duration::ZERO).await;
        replace_with_model_accounts(&harness, &[("A", &["m1"]), ("B", &["m2"]), ("C", &["m1"])]);
        mark_ready(&harness, &["A", "B", "C"]);
        set_pin(&harness, &["A", "B", "C"], &[]);
        assert!(harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "session-1",
            AccountKey("A".to_owned()),
        ));
        assert_eq!(
            harness.gateway.rebind_session_for_model("Busytools", "forge", "session-1", "m2"),
            ModelRebind::Rebound {
                from: AccountKey("A".to_owned()),
                to: AccountKey("B".to_owned()),
            },
        );
        assert!(harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "session-1",
            AccountKey("C".to_owned()),
        ));
        assert_eq!(
            harness.gateway.rollback_model_rebind("Busytools", "forge", "session-1", "m2"),
            None,
            "the rollback refuses a binding that moved off the rebound account",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            Some(AccountKey("C".to_owned())),
            "the binding stays on C, not overwritten with A",
        );
    }

    /// A session whose triple a release closed cannot bind again: a late
    /// forward selects nothing into it and answers 410 without reaching
    /// an upstream.
    #[tokio::test]
    async fn a_closed_session_segment_refuses_forwarding_with_410_gone() {
        let bound = harness(Duration::ZERO).await;
        pin_only(&bound, "OpenRouter");
        bound
            .gateway
            .pool
            .set_loading(&AccountKey("OpenRouter".to_owned()), crate::LoadingState::Ready);
        bound.gateway.bindings.close("Busytools", "forge", "session-1");

        let response = post_as_cli(&format!("{}/v1/messages?beta=true", bound.client_url)).await;
        assert_eq!(
            response.status(),
            StatusCode::GONE,
            "a closed session segment refuses the forward",
        );
        let body = response.text().await.expect("body");
        assert!(
            body.contains("Busytools") && body.contains("session-1"),
            "the refusal names the org and session, got: {body}",
        );
        assert!(
            bound.requests.lock().is_empty(),
            "nothing reaches an upstream for a closed session segment",
        );
        assert_eq!(
            bound.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the closed triple stays unbound",
        );

        // A closed triple whose pinned account does not serve the
        // requested model would fail selection; the closed check runs
        // before selection, so it still answers 410 with no upstream.
        let selectless = harness(Duration::ZERO).await;
        pin_only(&selectless, "Anthropic");
        selectless
            .gateway
            .pool
            .set_loading(&AccountKey("Anthropic".to_owned()), crate::LoadingState::Ready);
        selectless.gateway.bindings.close("Busytools", "forge", "session-1");

        let response = post_model(&selectless.client_url, "glm-5.3-flash").await;
        assert_eq!(
            response.status(),
            StatusCode::GONE,
            "a closed triple answers 410 even when selection would fail",
        );
        let body = response.text().await.expect("body");
        assert!(
            body.contains("Busytools") && body.contains("session-1"),
            "the refusal names the org and session, got: {body}",
        );
        assert!(
            selectless.requests.lock().is_empty(),
            "nothing reaches an upstream for a closed session segment",
        );
        assert_eq!(
            selectless.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the closed triple stays unbound",
        );
    }

    /// A closed triple is refused by `select_and_bind` itself, so the
    /// selection never writes a binding into a closed segment; the
    /// loud route refusal answers 410.
    #[tokio::test]
    async fn select_and_bind_refuses_a_closed_segment() {
        let harness = harness(Duration::ZERO).await;
        pin_only(&harness, "OpenRouter");
        harness
            .gateway
            .pool
            .set_loading(&AccountKey("OpenRouter".to_owned()), crate::LoadingState::Ready);
        harness.gateway.bindings.close("Busytools", "forge", "session-1");

        let result =
            harness.gateway.select_and_bind("Busytools", "forge", "session-1", "glm-5.3-flash");
        assert!(
            matches!(
                &result,
                Err(RouteSelectionFailure::Closed { org, project, session })
                    if org == "Busytools" && project == "forge" && session == "session-1"
            ),
            "a closed segment is refused rather than rebound",
        );
        assert_eq!(
            harness.gateway.bindings.binding_for("Busytools", "forge", "session-1"),
            None,
            "the closed segment stays unbound",
        );

        let response = harness
            .gateway
            .select_or_fail("Busytools", "forge", "session-1", "glm-5.3-flash")
            .expect_err("a closed segment fails the route selection");
        assert_eq!(
            response.status(),
            StatusCode::GONE,
            "the route answers 410 for a closed segment",
        );
    }

    /// `select_for` answers the walk for an org and model WITHOUT
    /// binding: the spawn calls it and registers its own binding, and
    /// the launchpad reads it to show what a spawn would do.
    #[test]
    fn select_for_walks_without_binding() {
        let account = |name: &str| forge_primitives::account::LoadedAccount {
            display_name: name.to_owned(),
            provider: forge_primitives::account::Provider::Anthropic,
            base_url: None,
            models: vec!["claude-sonnet-5".to_owned()],
            model_aliases: std::collections::HashMap::new(),
            model_slugs: std::collections::HashMap::new(),
            env: std::collections::HashMap::new(),
        };
        let pool = Arc::new(crate::AccountPool::new(&[account("Cooling"), account("Ready")]));
        for name in ["Cooling", "Ready"] {
            pool.set_loading(&AccountKey(name.to_owned()), crate::LoadingState::Ready);
        }
        let gateway = Gateway::new(Arc::clone(&pool), reqwest::Client::new());
        gateway.set_org_pins([(
            "Default".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["Cooling".to_owned(), "Ready".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        // The first account in walk order is inside a rotation cooldown.
        gateway.rotation.lock().cool_down(
            &AccountKey("Cooling".to_owned()),
            SystemTime::now() + Duration::from_secs(60),
        );

        let selected = gateway
            .select_for("Default", "claude-sonnet-5")
            .expect("the ready account serves the model");
        assert_eq!(selected, AccountKey("Ready".to_owned()), "the walk skips a cooling account");
        assert!(
            pool.provider(&selected).is_some(),
            "the walk only ever returns an account the pool holds. A spawn's registration comes \
             from `provider` on this key, so this is what keeps a pooled session's registration \
             `Some` - and with it the bridge's id slot non-empty",
        );
        assert_eq!(
            gateway.bindings.binding_for("Default", "project", "session"),
            None,
            "selection writes no binding; the caller owns that",
        );
    }

    /// **The read surface's walk answers while the account is cooling.** A
    /// chip must name the account a spawn would land on once the window
    /// lifts, and the selecting walk keeps refusing exactly as it did.
    fn cooling_account(name: &str) -> forge_primitives::account::LoadedAccount {
        forge_primitives::account::LoadedAccount {
            display_name: name.to_owned(),
            provider: forge_primitives::account::Provider::Anthropic,
            base_url: None,
            models: vec!["claude-sonnet-5".to_owned()],
            model_aliases: std::collections::HashMap::new(),
            model_slugs: std::collections::HashMap::new(),
            env: std::collections::HashMap::new(),
        }
    }

    /// **The read names the account a spawn lands on first, not the
    /// first-pinned one.** With two cooling accounts the walk thaws the one
    /// whose reset is soonest, so pin order alone names the wrong account.
    #[test]
    fn cooling_account_serving_names_the_account_that_thaws_first() {
        let pool = Arc::new(crate::AccountPool::new(&[
            cooling_account("First"),
            cooling_account("Second"),
        ]));
        for name in ["First", "Second"] {
            pool.set_loading(&AccountKey(name.to_owned()), crate::LoadingState::Ready);
        }
        let gateway = Gateway::new(Arc::clone(&pool), reqwest::Client::new());
        gateway.set_org_pins([(
            "Default".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["First".to_owned(), "Second".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        let now = SystemTime::now();
        let first_until = now + Duration::from_secs(2 * 3600);
        let second_until = now + Duration::from_secs(10 * 60);
        gateway.rotation.lock().cool_down(&AccountKey("First".to_owned()), first_until);
        gateway.rotation.lock().cool_down(&AccountKey("Second".to_owned()), second_until);

        assert!(
            matches!(
                gateway.select_for("Default", "claude-sonnet-5"),
                Err(SelectFailure::BudgetExhausted { .. }),
            ),
            "selection keeps refusing a cooling walk",
        );
        assert_eq!(
            gateway.cooling_account_serving("Default", "claude-sonnet-5"),
            Some(AccountKey("Second".to_owned())),
            "the read names the account whose cooldown ends first",
        );
        assert_eq!(
            gateway.bindings.binding_for("Default", "project", "session"),
            None,
            "the read writes no binding",
        );

        // The claim itself: thaw the second account and the walk takes it.
        gateway
            .rotation
            .lock()
            .cool_down(&AccountKey("Second".to_owned()), now - Duration::from_secs(1));
        assert_eq!(
            gateway
                .select_for("Default", "claude-sonnet-5")
                .expect("the thawed account is selectable"),
            AccountKey("Second".to_owned()),
            "the first spawn after the read lands on the account it named",
        );
    }

    /// One cooling account declaring the model is the read's answer, and a
    /// cooling account the model does not name is not.
    #[test]
    fn cooling_account_serving_respects_the_declared_model() {
        let mut elsewhere = cooling_account("Elsewhere");
        elsewhere.models = vec!["claude-opus-5".to_owned()];
        let pool = Arc::new(crate::AccountPool::new(&[cooling_account("Serving"), elsewhere]));
        for name in ["Serving", "Elsewhere"] {
            pool.set_loading(&AccountKey(name.to_owned()), crate::LoadingState::Ready);
        }
        let gateway = Gateway::new(Arc::clone(&pool), reqwest::Client::new());
        gateway.set_org_pins([(
            "Default".to_owned(),
            crate::selection::OrgPin {
                accounts: vec!["Elsewhere".to_owned(), "Serving".to_owned()],
                fallback_accounts: Vec::new(),
            },
        )]);
        let now = SystemTime::now();
        gateway
            .rotation
            .lock()
            .cool_down(&AccountKey("Serving".to_owned()), now + Duration::from_secs(3600));

        assert_eq!(
            gateway.cooling_account_serving("Default", "claude-sonnet-5"),
            Some(AccountKey("Serving".to_owned())),
            "only the account declaring the model answers the read",
        );
    }

    /// **A cooldown write is published, with the end a reader sleeps to.** A
    /// project row's bindable answer changes on the cool and again on the
    /// clock-driven thaw; the gateway owns both moments and the reader
    /// outside this crate can only learn the first from a write.
    #[tokio::test]
    async fn a_cooldown_write_is_published_with_its_end() {
        let pool = Arc::new(crate::AccountPool::empty_for_test());
        let gateway = Gateway::new(pool, reqwest::Client::new());
        let watch = gateway.rotation_watch();
        let key = AccountKey("Cooling".to_owned());
        let now = SystemTime::now();
        assert_eq!(gateway.soonest_cooldown_end(now), None, "nothing is cooling yet");
        assert!(!watch.has_changed().expect("this test holds the watch"), "nothing published yet");

        let reset_at =
            now.duration_since(std::time::UNIX_EPOCH).expect("after the epoch").as_secs() + 60;
        gateway.report_probe_limit(&key, Some(reset_at));

        assert!(
            watch.has_changed().expect("this test holds the watch"),
            "the cooldown write is published, or the roster never learns of it",
        );
        assert_eq!(
            gateway.soonest_cooldown_end(SystemTime::now()),
            Some(crate::rotation::reset_instant(reset_at)),
            "the published end is the one the reader sleeps to",
        );
    }

    /// A synthetic error with a hand-picked cause, so the chain walker and
    /// the classifier are exercised on shapes reqwest's own errors cannot
    /// be built into.
    #[derive(Debug)]
    struct Chained {
        message: &'static str,
        source: Option<Box<Chained>>,
    }

    impl std::fmt::Display for Chained {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str(self.message)
        }
    }

    impl std::error::Error for Chained {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            self.source.as_ref().map(|source| source.as_ref() as &(dyn std::error::Error + 'static))
        }
    }

    fn chain(messages: &[&'static str]) -> Chained {
        let mut messages = messages.to_vec();
        let mut error =
            Chained { message: messages.pop().expect("a chain has a root layer"), source: None };
        while let Some(message) = messages.pop() {
            error = Chained { message, source: Some(Box::new(error)) };
        }
        error
    }

    /// A `source()` that returns itself, the shape the depth cap exists for.
    #[derive(Debug)]
    struct Loops;

    impl std::fmt::Display for Loops {
        fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("loops forever")
        }
    }

    impl std::error::Error for Loops {
        fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
            Some(self)
        }
    }

    /// reqwest's own `Display` is the top layer only; the cause a reader
    /// needs (DNS, connect, TLS, reset, EMFILE) sits below it, so the whole
    /// walk has to cross in one line.
    #[test]
    fn the_chain_describer_names_every_cause() {
        let flat = Chained { message: "request failed", source: None };
        assert_eq!(
            describe_error_chain(&flat),
            "request failed",
            "a flat error is its own whole chain",
        );

        let nested = chain(&[
            "error sending request for url (https://openrouter.ai/api/v1/messages)",
            "client error (Connect)",
            "tcp connect error: Connection refused",
        ]);
        assert_eq!(
            describe_error_chain(&nested),
            "error sending request for url (https://openrouter.ai/api/v1/messages) -> client \
             error (Connect) -> tcp connect error: Connection refused",
            "every layer crosses, top first and root last",
        );

        // A wrapper whose Display delegates to its cause renders the same text
        // twice; the walk has to pass it and still reach the root.
        assert_eq!(
            describe_error_chain(&chain(&["same text", "same text", "the root"])),
            "same text -> the root",
            "the repeat is skipped, the root below it is not lost",
        );

        // A capped chain says so, so its last line cannot read as the root -
        // and a source that returns itself terminates.
        let messages: [&str; 20] = [
            "layer 0", "layer 1", "layer 2", "layer 3", "layer 4", "layer 5", "layer 6", "layer 7",
            "layer 8", "layer 9", "layer 10", "layer 11", "layer 12", "layer 13", "layer 14",
            "layer 15", "layer 16", "layer 17", "layer 18", "layer 19",
        ];
        let described = describe_error_chain(&chain(&messages));
        assert!(
            described.ends_with("... (truncated at 16 layers)"),
            "a capped chain carries the marker: {described}",
        );
        assert_eq!(
            described.split(" -> ").count(),
            MAX_ERROR_CHAIN_DEPTH + 1,
            "the walk keeps the cap and adds the marker: {described}",
        );

        let looped = describe_error_chain(&Loops);
        assert!(
            looped.ends_with("... (truncated at 16 layers)"),
            "a self-referential source terminates at the cap: {looped}",
        );
    }

    /// The kind has to come off the chain, not the top, and every real
    /// reqwest connect-phase error carries a `client error (Connect)`
    /// wrapper above its cause - so each connect-phase case here holds a
    /// "connect" token above its own kind, pinning the precedence and not
    /// just the needles. The send-phase cases below it open with `client
    /// error (SendRequest)` instead.
    #[test]
    fn the_classifier_reads_the_kind_off_the_chain() {
        let cases = [
            (
                chain(&[
                    "error sending request for url (https://openrouter.ai/api/v1/messages)",
                    "client error (Connect)",
                    "dns error: failed to lookup address information: nodename nor servname \
                     provided, or not known",
                ]),
                ForwardFailureKind::Dns,
            ),
            (
                chain(&[
                    "error sending request",
                    "client error (Connect)",
                    "tcp connect error: Connection refused",
                ]),
                ForwardFailureKind::Connect,
            ),
            (
                chain(&["error sending request", "client error (Connect)", "tls handshake eof"]),
                ForwardFailureKind::Tls,
            ),
            (
                chain(&[
                    "error sending request",
                    "client error (Connect)",
                    "connection reset by peer",
                ]),
                ForwardFailureKind::Reset,
            ),
            (
                chain(&[
                    "error sending request",
                    "client error (Connect)",
                    "connection closed before message completed",
                ]),
                ForwardFailureKind::Closed,
            ),
            (
                chain(&["error sending request", "client error (Connect)", "operation timed out"]),
                ForwardFailureKind::Timeout,
            ),
            (
                chain(&[
                    "error sending request",
                    "client error (Connect)",
                    "tcp connect error: Too many open files (os error 24)",
                ]),
                ForwardFailureKind::Fd,
            ),
            (
                // The only matching token is upper case: the classifier has
                // to fold before it compares.
                chain(&[
                    "error sending request",
                    "client error (Connect)",
                    "TLS handshake failure",
                ]),
                ForwardFailureKind::Tls,
            ),
            (
                // reqwest's top Display embeds the request URL; a host
                // carrying a kind word there must not decide the kind.
                chain(&[
                    "error sending request for url (https://ssl-proxy.internal/v1/messages)",
                    "tcp connect error: Connection refused",
                ]),
                ForwardFailureKind::Connect,
            ),
            (
                // The measured shape behind every gateway_forward_failed
                // record of 2026-11-14: a peer RST_STREAM.
                chain(&[
                    "error sending request for url \
                     (https://openrouter.ai/api/v1/messages?beta=true)",
                    "client error (SendRequest)",
                    "http2 error",
                    "stream error received: unspecific protocol error detected",
                ]),
                ForwardFailureKind::Http2,
            ),
            (
                // A peer that closes the stream stays "closed". hyper sends
                // the h2 cause as its own source layer, so this pins both
                // the precedence and the search below the wrapper.
                chain(&[
                    "error sending request for url (https://openrouter.ai/api/v1/messages)",
                    "client error (SendRequest)",
                    "http2 error",
                    "connection closed because of a broken pipe",
                ]),
                ForwardFailureKind::Closed,
            ),
            (
                // The wrapper is not required for the h2 kind: the cause
                // layer's own words are enough.
                chain(&[
                    "error sending request for url (https://openrouter.ai/api/v1/messages)",
                    "client error (SendRequest)",
                    "stream error received: unspecific protocol error detected",
                ]),
                ForwardFailureKind::Http2,
            ),
            (
                // REFUSED_STREAM's cause layer carries "refused", which is
                // connect by precedence; the h2 kind sitting last is what
                // keeps that answer.
                chain(&[
                    "error sending request for url (https://openrouter.ai/api/v1/messages)",
                    "client error (SendRequest)",
                    "http2 error",
                    "refused stream before processing any application logic",
                ]),
                ForwardFailureKind::Connect,
            ),
            (
                // A flat error has no wrapper to skip, so its own text is
                // still evidence.
                Chained { message: "tcp connect error: Connection refused", source: None },
                ForwardFailureKind::Connect,
            ),
            (
                Chained { message: "something else entirely", source: None },
                ForwardFailureKind::Other,
            ),
        ];
        for (error, expected) in cases {
            assert_eq!(
                classify_forward_failure(&error),
                expected,
                "chain '{}' classifies as {expected:?}",
                describe_error_chain(&error),
            );
        }

        // A needle below the cap is never reached, so the classifier is
        // bounded by the same walk the describer uses.
        let mut messages: [&str; 20] = [
            "layer 0", "layer 1", "layer 2", "layer 3", "layer 4", "layer 5", "layer 6", "layer 7",
            "layer 8", "layer 9", "layer 10", "layer 11", "layer 12", "layer 13", "layer 14",
            "layer 15", "layer 16", "layer 17", "layer 18", "layer 19",
        ];
        messages[17] = "connection reset by peer";
        assert_eq!(
            classify_forward_failure(&chain(&messages)),
            ForwardFailureKind::Other,
            "the needle past the cap is not read",
        );
    }

    #[test]
    fn every_kind_names_itself() {
        for (kind, name) in [
            (ForwardFailureKind::Dns, "dns"),
            (ForwardFailureKind::Connect, "connect"),
            (ForwardFailureKind::Tls, "tls"),
            (ForwardFailureKind::Reset, "reset"),
            (ForwardFailureKind::Closed, "closed"),
            (ForwardFailureKind::Timeout, "timeout"),
            (ForwardFailureKind::Fd, "fd"),
            (ForwardFailureKind::Http2, "http2"),
            (ForwardFailureKind::Other, "other"),
        ] {
            assert_eq!(kind.as_str(), name);
        }
    }

    /// One captured record: level, target, and `name=value` fields.
    type CaughtRecord = (tracing::Level, &'static str, String);

    /// Every record a site emitted while the capture was installed.
    #[derive(Clone, Default)]
    struct Caught(Arc<std::sync::Mutex<Vec<CaughtRecord>>>);

    #[derive(Default)]
    struct Fields(String);

    impl tracing::field::Visit for Fields {
        fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
            if !self.0.is_empty() {
                self.0.push(' ');
            }
            let _ = std::fmt::write(&mut self.0, format_args!("{}={value:?}", field.name()));
        }
    }

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for Caught {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = Fields::default();
            event.record(&mut fields);
            self.0.lock().expect("capture").push((
                *event.metadata().level(),
                event.metadata().target(),
                fields.0,
            ));
        }
    }

    /// The line this change exists for: the 502 body carries no cause, so
    /// the record is the only place it survives. Deleting the warn block,
    /// demoting its level or dropping a field must fail here.
    #[tokio::test]
    async fn a_failed_forward_is_recorded_with_its_cause_chain() {
        use tracing_subscriber::layer::SubscriberExt;

        let harness = harness(Duration::ZERO).await;
        // A port the probe bound and dropped: the forward's connect is
        // refused for real, through reqwest's own error chain.
        let dead_port = free_port().await;
        let dead_upstream = format!("http://127.0.0.1:{dead_port}");
        let dead_env = HashMap::from([
            ("ANTHROPIC_BASE_URL".to_owned(), dead_upstream.clone()),
            ("ANTHROPIC_AUTH_TOKEN".to_owned(), "real-openrouter-key".to_owned()),
            ("ANTHROPIC_API_KEY".to_owned(), String::new()),
        ]);
        harness.gateway.pool.replace_accounts(&[forge_primitives::account::LoadedAccount {
            display_name: "OpenRouter".to_owned(),
            provider: forge_primitives::account::Provider::Openrouter,
            base_url: None,
            models: vec!["glm-5.3-flash".to_owned()],
            model_aliases: std::collections::HashMap::new(),
            model_slugs: std::collections::HashMap::new(),
            env: dead_env,
        }]);

        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);
        let response = post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
        let body = response.text().await.expect("a 502 body");
        assert!(body.starts_with("upstream request failed: "), "the 502 body is unchanged: {body}");

        let caught = caught.0.lock().expect("capture").clone();
        let ours: Vec<_> =
            caught.iter().filter(|(_, target, _)| *target == "forge_gateway::forward").collect();
        assert_eq!(ours.len(), 1, "one failed forward emits one record: {caught:?}");
        let (level, _, fields) = &ours[0];
        assert_eq!(*level, tracing::Level::WARN, "the line claims forge's own problem: {fields}");
        for needle in [
            "event_name=\"gateway_forward_failed\"",
            "account=OpenRouter",
            "org=Busytools",
            "project=forge",
            "session=session-1",
            "model=glm-5.3-flash",
            &format!("upstream={dead_upstream}/v1/messages?beta=true"),
            "kind=\"connect\"",
            "elapsed_ms=",
            "error_chain=",
            " -> ",
            "Connection refused",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
        assert!(
            !fields.contains("real-openrouter-key"),
            "the record must never carry the credential: {fields}",
        );
    }

    /// The other silent arm: the upstream answered and its head is already
    /// on the wire, so the body dying mid-stream is a cut the CLI retries
    /// with no cause. Deleting the stream's warn block, demoting its level
    /// or dropping a field must fail here.
    #[tokio::test]
    async fn a_stream_cut_after_the_headers_is_recorded_with_its_cause_chain() {
        use tracing_subscriber::layer::SubscriberExt;

        let harness = harness_with_body(Duration::from_millis(50), StubBody::Cut).await;
        let caught = Caught::default();
        let subscriber = tracing_subscriber::Registry::default().with(caught.clone());
        let _guard = tracing::subscriber::set_default(subscriber);

        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK, "the head reached the CLI before the cut");
        let first = response.chunk().await.expect("a first chunk").expect("chunk bytes");
        assert_eq!(&first[..], b"event: first\n", "the live prefix reached the CLI");
        let cut = response.chunk().await;
        assert!(cut.is_err(), "the body is cut mid-stream, not completed; got {cut:?}");

        let caught = caught.0.lock().expect("capture").clone();
        let ours: Vec<_> =
            caught.iter().filter(|(_, target, _)| *target == "forge_gateway::forward").collect();
        assert_eq!(ours.len(), 1, "one cut stream emits one record: {caught:?}");
        let (level, _, fields) = &ours[0];
        assert_eq!(*level, tracing::Level::WARN, "the line claims forge's own problem: {fields}");
        for needle in [
            "event_name=\"gateway_forward_stream_failed\"",
            "account=OpenRouter",
            "org=Busytools",
            "project=forge",
            "session=session-1",
            "model=glm-5.3-flash",
            &format!("upstream={}/v1/messages?beta=true", harness.upstream_url),
            "request_id=req-test",
            "status=200",
            "kind=\"closed\"",
            "stream_elapsed_ms=",
            "error_chain=",
            " -> ",
            "unexpected EOF during chunk size line",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
        // The clock is the stream's own: the stub holds the body for 50 ms
        // after its first chunk, so a clock taken at the error site reads 0.
        let elapsed = fields
            .split("stream_elapsed_ms=")
            .nth(1)
            .and_then(|rest| rest.split_whitespace().next())
            .and_then(|value| value.parse::<u128>().ok())
            .expect("the record carries the stream's elapsed ms");
        assert!(elapsed >= 50, "the stream ran for its own 50 ms at least; got {elapsed}");
        assert!(
            !fields.contains("real-openrouter-key"),
            "the record must never carry the credential: {fields}",
        );
    }

    /// Signalled by every `gateway_call_served` record, so a test waits for
    /// the spawned record task instead of sleeping.
    #[derive(Clone)]
    struct CallRecordSignal(Arc<tokio::sync::mpsc::UnboundedSender<()>>);

    impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for CallRecordSignal {
        fn on_event(
            &self,
            event: &tracing::Event<'_>,
            _ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let mut fields = Fields::default();
            event.record(&mut fields);
            if fields.0.contains("gateway_call_served") {
                let _ = self.0.send(());
            }
        }
    }

    /// Install the process-wide capture and its signal. The record is
    /// emitted from a task the stream spawns, so a thread-local subscriber
    /// would not see it; nextest runs each test in its own process.
    fn capture_call_records() -> (Caught, tokio::sync::mpsc::UnboundedReceiver<()>) {
        use tracing_subscriber::layer::SubscriberExt;

        let caught = Caught::default();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        let subscriber = tracing_subscriber::Registry::default()
            .with(caught.clone())
            .with(CallRecordSignal(Arc::new(tx)));
        tracing::subscriber::set_global_default(subscriber)
            .expect("the test process installs its capture once");
        (caught, rx)
    }

    /// Wait for the one record a completed call emits.
    async fn next_call_record(rx: &mut tokio::sync::mpsc::UnboundedReceiver<()>) {
        tokio::time::timeout(Duration::from_secs(10), rx.recv())
            .await
            .expect("the call record arrives after the stream ends")
            .expect("the capture holds its signal");
    }

    /// The line this change exists for: one completed OpenRouter call
    /// emits exactly one `gateway_call_served` record naming the account,
    /// the seat, the requested and served models, the serving host and the
    /// cost - and never the credential or any response content.
    #[tokio::test]
    async fn a_completed_call_logs_one_gateway_call_served_record() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecord).await;
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the recorded call completes cleanly");
        next_call_record(&mut records).await;
        tokio::task::yield_now().await;
        assert!(records.try_recv().is_err(), "a completed call logs exactly once");

        let records = forward_records(&caught);
        assert_eq!(records.len(), 1, "one completed call emits one record: {records:?}");
        let (level, fields) = &records[0];
        assert_eq!(
            *level,
            tracing::Level::DEBUG,
            "a completed call is not forge's problem: {fields}"
        );
        for needle in [
            "event_name=\"gateway_call_served\"",
            "account=OpenRouter",
            "org=Busytools",
            "project=forge",
            "session=session-1",
            "requested_model=glm-5.3-flash",
            "served_model=zai-org/glm-5.3-flash",
            "provider=Baidu",
            "partial=false",
            // `?cost` renders through `Debug`, which spells the small
            // figure in scientific notation.
            "cost=Some(4.6314e-6)",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
        assert!(
            !fields.contains("real-openrouter-key"),
            "the record must never carry the credential: {fields}",
        );
        assert!(
            !fields.contains("stub-secret-content"),
            "the record must never carry response content: {fields}",
        );
    }

    /// A stream that names no provider, with a `gen-` id on the response,
    /// gets one generation lookup: the host it names fills the record, the
    /// stream's own model wins, and the lookup's cost fills the gap the
    /// stream left.
    #[tokio::test]
    async fn a_missing_provider_falls_back_to_the_generation_endpoint_once() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;
        harness
            .script
            .lock()
            .push_back((200, vec![("x-generation-id".to_owned(), "gen-abc".to_owned())]));
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        {
            let requests = harness.requests.lock();
            let lookups: Vec<&Recorded> = requests
                .iter()
                .filter(|r| r.path_with_query.starts_with("/v1/generation"))
                .collect();
            assert_eq!(lookups.len(), 1, "exactly one generation lookup: {requests:?}");
            assert_eq!(
                lookups[0].path_with_query, "/v1/generation?id=gen-abc",
                "x-generation-id is read before request-id",
            );
            assert_eq!(
                lookups[0].first("authorization"),
                Some("Bearer real-openrouter-key"),
                "the lookup carries the account's bearer",
            );
        }

        let records = forward_records(&caught);
        assert_eq!(records.len(), 1, "the lookup still logs one record: {records:?}");
        let (_, fields) = &records[0];
        for needle in ["served_model=streamed-model", "provider=Baidu", "cost=Some(4.6314e-6)"] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
        assert!(
            !fields.contains("real-openrouter-key"),
            "the record must never carry the credential: {fields}",
        );
    }

    /// **A failed lookup is named.** The record says `lookup="failed"` and
    /// carries the id it tried; the error lands on its own debug event with
    /// the id and the reason, so a host the lookup could not fetch is not
    /// mistaken for a call whose stream named none.
    #[tokio::test]
    async fn a_failed_generation_lookup_is_named_and_still_records() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;
        harness
            .script
            .lock()
            .push_back((200, vec![("x-generation-id".to_owned(), "gen-broken".to_owned())]));
        harness
            .generation
            .lock()
            .push_back(GenerationAnswer::Fixed { status: 500, body: "upstream boom".to_owned() });
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        {
            let requests = harness.requests.lock();
            let lookups: Vec<&Recorded> = requests
                .iter()
                .filter(|r| r.path_with_query.starts_with("/v1/generation"))
                .collect();
            assert_eq!(lookups.len(), 1, "exactly one lookup: {requests:?}");
            assert_eq!(lookups[0].path_with_query, "/v1/generation?id=gen-broken");
        }

        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "the record still lands: {records:?}");
        let (level, fields) = served[0];
        assert_eq!(
            *level,
            tracing::Level::DEBUG,
            "a lookup miss on a completed call is not forge's problem: {fields}",
        );
        for needle in [
            "event_name=\"gateway_call_served\"",
            "generation_id=gen-broken",
            "lookup=\"failed\"",
            "provider=-",
            "served_model=streamed-model",
            "cost=None",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }

        let failed: Vec<&(tracing::Level, String)> = records
            .iter()
            .filter(|(_, fields)| fields.contains("gateway_generation_lookup_failed"))
            .collect();
        assert_eq!(failed.len(), 1, "the failed lookup logs its own error: {records:?}");
        let (level, fields) = failed[0];
        assert_eq!(*level, tracing::Level::DEBUG, "the lookup's miss is debug: {fields}");
        for needle in
            ["event_name=\"gateway_generation_lookup_failed\"", "generation_id=gen-broken"]
        {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
        assert!(fields.contains("500"), "the error names the status: {fields}");
        assert!(
            !fields.contains("real-openrouter-key"),
            "the error never carries the credential: {fields}",
        );
    }

    /// **The lookup's bound is enforced.** A generation endpoint that
    /// sends its head and then nothing is cut at the gateway's own lookup
    /// bound; the record still lands and says the lookup failed, rather
    /// than its task waiting on the endpoint.
    #[tokio::test]
    async fn a_silent_generation_endpoint_fails_the_lookup_at_its_bound() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;
        harness.gateway.set_generation_lookup_timeout_for_test(Duration::from_millis(100));
        harness
            .script
            .lock()
            .push_back((200, vec![("x-generation-id".to_owned(), "gen-silent".to_owned())]));
        harness.generation.lock().push_back(GenerationAnswer::Silent);
        let started = Instant::now();
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "the shortened bound ended the lookup before the ten-second default",
        );

        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "the record still lands: {records:?}");
        let (_, fields) = served[0];
        for needle in [
            "generation_id=gen-silent",
            "lookup=\"failed\"",
            "provider=-",
            "served_model=streamed-model",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// The bound without a declared length: a body streamed past it
    /// fails the lookup rather than growing the record task's memory.
    #[tokio::test]
    async fn a_generation_body_streamed_past_the_bound_fails_the_lookup() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;
        harness
            .script
            .lock()
            .push_back((200, vec![("x-generation-id".to_owned(), "gen-streamed".to_owned())]));
        harness.generation.lock().push_back(GenerationAnswer::ChunkedOversized);
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "the record still lands: {records:?}");
        let (_, fields) = served[0];
        for needle in ["generation_id=gen-streamed", "lookup=\"failed\"", "provider=-"] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// **A stream cut after its start still records the call it saw
    /// begin.** Completion is the stream's end, clean or cut;
    /// `message_stop` is not required.
    #[tokio::test]
    async fn a_cut_after_the_start_still_logs_one_gateway_call_served_record() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordCut).await;
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(cut, "the stub's body is cut after the start");
        next_call_record(&mut records).await;

        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "a cut call emits exactly one record: {records:?}");
        let (_, fields) = served[0];
        for needle in ["partial=true", "served_model=cut-model", "provider=Baidu"] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// Both id headers carry different `gen-` values: `x-generation-id` is
    /// read before `request-id`, and the lookup's own URL proves which one
    /// was used.
    #[tokio::test]
    async fn the_x_generation_id_header_wins_over_request_id() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;
        harness.script.lock().push_back((
            200,
            vec![
                ("x-generation-id".to_owned(), "gen-from-x".to_owned()),
                ("request-id".to_owned(), "gen-from-request".to_owned()),
            ],
        ));
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        let lookups: Vec<String> = harness
            .requests
            .lock()
            .iter()
            .filter(|recorded| recorded.path_with_query.starts_with("/v1/generation"))
            .map(|recorded| recorded.path_with_query.clone())
            .collect();
        assert_eq!(
            lookups,
            vec!["/v1/generation?id=gen-from-x".to_owned()],
            "x-generation-id is read before request-id",
        );
        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "one record: {records:?}");
        assert!(served[0].1.contains("generation_id=gen-from-x"), "{}", served[0].1);
    }

    /// The stream's own `usage.cost` wins over the lookup's `total_cost`;
    /// the lookup still fills the host the stream did not name.
    #[tokio::test]
    async fn the_streams_cost_wins_over_the_lookups_total_cost() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamedWithCost).await;
        harness
            .script
            .lock()
            .push_back((200, vec![("x-generation-id".to_owned(), "gen-cost".to_owned())]));
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "one record: {records:?}");
        let (_, fields) = served[0];
        for needle in [
            "lookup=\"filled\"",
            "provider=Baidu",
            "served_model=streamed-model",
            "cost=Some(1.23e-5)",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// The lookup's cost fallback: `total_cost` when the answer carries
    /// one, else `usage`.
    #[tokio::test]
    async fn a_lookup_fills_the_cost_from_total_cost_else_usage() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;

        let cases = [
            (
                r#"{"data":{"provider_name":"Baidu","usage":0.0000099}}"#.to_owned(),
                "cost=Some(9.9e-6)",
            ),
            (
                r#"{"data":{"provider_name":"Baidu","total_cost":0.0000046314,"usage":0.0000099}}"#
                    .to_owned(),
                "cost=Some(4.6314e-6)",
            ),
        ];
        for (body, expected) in cases {
            harness
                .script
                .lock()
                .push_back((200, vec![("x-generation-id".to_owned(), "gen-cost".to_owned())]));
            harness.generation.lock().push_back(GenerationAnswer::Fixed { status: 200, body });
            let mut response =
                post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
            assert_eq!(response.status(), StatusCode::OK);
            let (_, cut) = read_body(&mut response).await;
            assert!(!cut, "the observed stream completes");
            next_call_record(&mut records).await;
            let records = forward_records(&caught);
            assert!(
                records.iter().any(|(_, fields)| fields.contains(expected)),
                "{expected} missing from {records:?}",
            );
        }
    }

    /// A stream that names its provider needs no fallback: with a `gen-`
    /// id present, no generation GET is made, the record still names the
    /// id the response carried, and `lookup` says why no fallback ran.
    #[tokio::test]
    async fn no_lookup_is_made_when_the_stream_named_the_provider() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecord).await;
        harness
            .script
            .lock()
            .push_back((200, vec![("x-generation-id".to_owned(), "gen-unused".to_owned())]));
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        assert_eq!(
            harness.requests.lock().len(),
            1,
            "only the POST: a named provider makes no generation lookup",
        );
        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "one record: {records:?}");
        let (_, fields) = served[0];
        for needle in
            ["provider=Baidu", "generation_id=gen-unused", "lookup=\"skipped-provider-known\""]
        {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// With no block configured, a body already carrying a top-level
    /// `provider` object forwards untouched.
    #[tokio::test]
    async fn an_openrouter_body_carrying_provider_forwards_untouched_with_no_block() {
        let harness = harness(Duration::ZERO).await;
        let response = reqwest::Client::new()
            .post(format!("{}/v1/messages?beta=true", harness.client_url))
            .header(CONTENT_TYPE, "application/json")
            .body(r#"{"model":"glm-5.3-flash","messages":[],"provider":{"quantizations":["fp4"]}}"#)
            .send()
            .await
            .expect("gateway responds");
        assert_eq!(response.status(), StatusCode::OK);
        let recorded = harness.requests.lock().first().expect("the upstream saw a request").clone();
        assert_eq!(
            recorded.body,
            r#"{"model":"zai-org/glm-5.3-flash","messages":[],"provider":{"quantizations":["fp4"]}}"#,
            "no block means the body forwards as it came, provider object included",
        );
    }

    /// The observer rides OpenRouter forwards only: an Anthropic stream
    /// carrying `message_start` emits no call record.
    #[tokio::test]
    async fn an_anthropic_stream_carrying_message_start_emits_no_record() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecord).await;
        harness.gateway.bindings.bind(
            "Busytools",
            "forge",
            "session-1",
            AccountKey("Anthropic".to_owned()),
        );

        let mut response = post_model(&harness.client_url, "claude-sonnet-5").await;
        assert_eq!(response.status(), StatusCode::OK);
        let (body, cut) = read_body(&mut response).await;
        assert!(!cut, "the anthropic stream completes");
        assert!(body.starts_with(b"event: message_start\n"), "the stream reached the CLI");
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert!(records.try_recv().is_err(), "an anthropic call logs no record");
        assert!(
            forward_records(&caught).is_empty(),
            "the observer never attaches to a non-OpenRouter forward",
        );
    }

    /// A response id that is not a `gen-` identifier names no lookup: the
    /// record still lands, with the provider drawn as `-` and the cost the
    /// stream carried (none here).
    #[tokio::test]
    async fn a_non_generation_id_skips_the_fallback_and_still_records() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        assert_eq!(
            harness.requests.lock().len(),
            1,
            "only the POST: a non-generation id makes no lookup",
        );
        let records = forward_records(&caught);
        assert_eq!(records.len(), 1, "the record still lands: {records:?}");
        let (_, fields) = &records[0];
        for needle in [
            "served_model=streamed-model",
            "provider=-",
            "cost=None",
            "generation_id=-",
            "lookup=\"skipped-no-id\"",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// **A lone `\r` is an SSE line end.** A stream framed with bare CRs
    /// must yield its `message_start` to the observer just as an LF-framed
    /// one does, and its bytes still forward untouched.
    #[tokio::test]
    async fn a_cr_framed_stream_records_the_call() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordCr).await;
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (body, cut) = read_body(&mut response).await;
        assert!(!cut, "the CR-framed body completes");
        assert_eq!(
            body,
            b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"cr-framed\",\"provider\":\"Baidu\"}}\r\r",
            "every byte reaches the CLI unchanged",
        );
        next_call_record(&mut records).await;

        let records = forward_records(&caught);
        assert_eq!(records.len(), 1, "a CR-framed start records the call: {records:?}");
        let (_, fields) = &records[0];
        for needle in
            ["event_name=\"gateway_call_served\"", "served_model=cr-framed", "provider=Baidu"]
        {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// The `\n` of a CRLF pair is skipped only where it immediately
    /// follows the `\r`. A `\n` further along the same pending bytes ends
    /// the line it terminates; skipping it instead drops that line from
    /// the observer. This chunk mixes a bare CR, an LF and a CRLF, so a
    /// line that ends in LF right after a bare CR must still classify.
    #[test]
    fn a_mixed_ending_chunk_classifies_every_line() {
        let mut observer = CallObserver::default();
        observer.observe(
            b"event: ping\rdata: {\"type\":\"message_start\",\"message\":{\"model\":\"mixed\",\"provider\":\"Baidu\"}}\ndata: {\"type\":\"message_delta\",\"usage\":{\"cost\":0.5}}\r\n",
        );
        assert!(
            observer.saw_start,
            "the LF-terminated message_start after a bare CR is classified",
        );
        assert_eq!(observer.model.as_deref(), Some("mixed"));
        assert_eq!(observer.cost, Some(0.5), "the CRLF-terminated delta is classified");
    }

    /// The same mixing with the bare CR at the end of one chunk and the
    /// LF-terminated line in the next: the carried `\r` must not swallow
    /// the following line.
    #[test]
    fn a_split_ending_classifies_the_next_chunks_first_line() {
        let mut observer = CallObserver::default();
        observer.observe(b"event: ping\r");
        observer.observe(
            b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"split\",\"provider\":\"Baidu\"}}\n\n",
        );
        assert!(
            observer.saw_start,
            "the message_start after a CR from the previous chunk is classified",
        );
        assert_eq!(observer.model.as_deref(), Some("split"));
    }

    /// A single data line past the observer's bound disables observation:
    /// every byte still reaches the CLI untouched, and no call record is
    /// emitted. The line is a **valid** `message_start` padded past the
    /// bound, so removing the bound would let it parse and a record would
    /// land: the no-record assertion is what pins the bound. The give-up
    /// itself is recorded once, naming the stream and the line it
    /// measured, so a stream that stopped being observed is not silent.
    #[tokio::test]
    async fn an_unobservable_call_leaves_the_stream_untouched() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::OversizedLine).await;
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (body, cut) = tokio::time::timeout(Duration::from_secs(10), read_body(&mut response))
            .await
            .expect("the oversized body completes");
        assert!(!cut, "the stream forwards whole");
        let prefix: &[u8] = b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"padded-model\",\"provider\":\"Baidu\"},\"pad\":\"";
        assert_eq!(body.len(), prefix.len() + 70 * 1024 + 3, "every byte reached the CLI");
        assert!(body.starts_with(prefix) && body.ends_with(b"\"}\n"));

        // A call record would be emitted by a spawned task; a
        // current-thread runtime runs it on this thread at the next
        // yield, so a few yields are enough to prove none was spawned.
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert!(records.try_recv().is_err(), "an unobserved call logs no call record");

        let captured = forward_records(&caught);
        assert_eq!(captured.len(), 1, "the give-up is recorded exactly once: {captured:?}");
        let (level, fields) = &captured[0];
        assert_eq!(
            *level,
            tracing::Level::DEBUG,
            "an oversized line is the session's work, not forge's problem: {fields}",
        );
        for needle in [
            "event_name=\"gateway_observe_disabled\"",
            "account=OpenRouter",
            "org=Busytools",
            "project=forge",
            "session=session-1",
            "model=glm-5.3-flash",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
        let line_bytes = field_u64(fields, "line_bytes");
        assert!(
            line_bytes > OBSERVED_LINE_LIMIT as u64,
            "the record names the line's measured size: {line_bytes}",
        );
        assert!(
            !fields.contains("gateway_call_served"),
            "no call record lands for an unobserved call: {fields}",
        );
    }

    /// **A give-up after the start still records, and says the record is
    /// partial.** The stream had already said how the call began, so the
    /// one record keeps what was observed and names the loss; the give-up
    /// line and the record are one each.
    #[tokio::test]
    async fn a_give_up_after_the_start_logs_one_partial_record() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::StartThenOversizedLine).await;
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = tokio::time::timeout(Duration::from_secs(10), read_body(&mut response))
            .await
            .expect("the oversized stream completes");
        assert!(!cut, "the stream forwards whole");
        next_call_record(&mut records).await;

        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "the call it saw begin still records: {records:?}");
        let (_, fields) = served[0];
        for needle in ["partial=true", "served_model=partial-model", "provider=Baidu"] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
        let give_ups: Vec<&(tracing::Level, String)> = records
            .iter()
            .filter(|(_, fields)| fields.contains("gateway_observe_disabled"))
            .collect();
        assert_eq!(give_ups.len(), 1, "one give-up record for the stream: {records:?}");
    }

    /// **Observation gives up once per stream, not once per line.** A
    /// second oversized line after the give-up must not log a second
    /// record: the stream is already unobserved and every byte still
    /// forwards.
    #[tokio::test]
    async fn a_second_oversized_line_logs_no_second_give_up() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::TwoOversizedLines).await;
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (body, cut) = tokio::time::timeout(Duration::from_secs(10), read_body(&mut response))
            .await
            .expect("the oversized stream completes");
        assert!(!cut, "the stream forwards whole");
        assert_eq!(
            body.len(),
            2 * (OBSERVED_LINE_LIMIT + 1024) + 2,
            "every byte of both lines reached the CLI",
        );
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert!(records.try_recv().is_err(), "no call record lands for an unobserved stream");
        let captured = forward_records(&caught);
        let give_ups: Vec<&(tracing::Level, String)> = captured
            .iter()
            .filter(|(_, fields)| fields.contains("gateway_observe_disabled"))
            .collect();
        assert_eq!(give_ups.len(), 1, "one give-up per stream, not per line: {captured:?}");
    }

    /// A record context with no fallback lookup to run: the provider is
    /// named, so the record task touches no network.
    fn record_context_for_test() -> CallContext {
        CallContext {
            client: reqwest::Client::new(),
            upstream: "http://127.0.0.1:1".to_owned(),
            credential: "test-credential".to_owned(),
            account: "OpenRouter".to_owned(),
            org: "Busytools".to_owned(),
            project: "forge".to_owned(),
            session: "session-1".to_owned(),
            requested_model: "glm-5.3-flash".to_owned(),
            generation_id: None,
            lookup_timeout: GENERATION_LOOKUP_TIMEOUT,
        }
    }

    /// **A body the client drops mid-stream is a call that still
    /// completed.** The disconnect drops the stream instead of reaching
    /// its end, and the one-shot finish has to run from the drop or the
    /// call leaves no record at all.
    #[tokio::test]
    async fn a_dropped_stream_records_the_call_it_saw_start() {
        let (caught, mut records) = capture_call_records();

        let inner = futures_util::stream::once(async {
            Ok::<Frame<Bytes>, BoxError>(Frame::data(Bytes::from_static(
                b"data: {\"type\":\"message_start\",\"message\":{\"model\":\"dropped-model\",\"provider\":\"Baidu\"}}\n\n",
            )))
        });
        let mut observed = ObservedStream::new(Box::pin(inner), record_context_for_test());
        let first = observed.next().await.expect("the start reaches the client").expect("bytes");
        assert!(first.data_ref().is_some(), "the start chunk reached the client before the drop");
        drop(observed);

        next_call_record(&mut records).await;
        let records = forward_records(&caught);
        assert_eq!(records.len(), 1, "a dropped stream still logs its call: {records:?}");
        let (_, fields) = &records[0];
        for needle in [
            "event_name=\"gateway_call_served\"",
            "partial=true",
            "served_model=dropped-model",
            "provider=Baidu",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// **A completed stream's drop logs nothing more.** The end of the
    /// stream and the drop of its body both run the one-shot finish, so
    /// a client that reads a response to its end and then drops it must
    /// still leave exactly one record. Without the finish flag the drop
    /// spawns a second record for the same call.
    #[tokio::test]
    async fn a_completed_stream_dropped_after_its_end_records_once() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecord).await;
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the recorded call completes cleanly");
        next_call_record(&mut records).await;

        drop(response);
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
        assert!(
            records.try_recv().is_err(),
            "dropping a stream that already ended logs no second record",
        );
        let records = forward_records(&caught);
        assert_eq!(records.len(), 1, "one completed call emits one record: {records:?}");
    }

    /// AC12: a stream that names no provider is looked up once for it,
    /// and a `message_start` that names no model leaves `served_model`
    /// for that lookup to fill from the answer.
    #[tokio::test]
    async fn a_lookup_fills_a_missing_served_model() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordNoModel).await;
        harness
            .script
            .lock()
            .push_back((200, vec![("x-generation-id".to_owned(), "gen-model".to_owned())]));
        harness.generation.lock().push_back(GenerationAnswer::Fixed {
            status: 200,
            body: r#"{"data":{"provider_name":"Baidu","model":"looked-up-model"}}"#.to_owned(),
        });
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "one record: {records:?}");
        let (_, fields) = served[0];
        for needle in [
            "served_model=looked-up-model",
            "provider=Baidu",
            "generation_id=gen-model",
            "lookup=\"filled\"",
        ] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// AC12: with no qualifying id no lookup runs, and the record still
    /// carries the cost the stream itself parsed.
    #[tokio::test]
    async fn a_stream_carried_cost_survives_with_no_lookup_id() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamedWithCost).await;
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        assert_eq!(
            harness.requests.lock().len(),
            1,
            "only the POST: no qualifying id makes no lookup",
        );
        let records = forward_records(&caught);
        assert_eq!(records.len(), 1, "the record still lands: {records:?}");
        let (_, fields) = &records[0];
        for needle in
            ["cost=Some(1.23e-5)", "provider=-", "generation_id=-", "lookup=\"skipped-no-id\""]
        {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// **The declared length is a bound of its own.** An answer that
    /// arrives with its own `Content-Length` over the bound is refused by
    /// the declared-length check before its body is read, and the failure
    /// names that bound. Removing the check leaves only the streaming
    /// read, whose refusal reads differently, so the named bound is what
    /// pins the declared check rather than the read-time one.
    #[tokio::test]
    async fn a_generation_body_declaring_an_oversized_length_fails_the_lookup() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;
        let head = r#"{"data":{"provider_name":"Baidu","pad":""#;
        let tail = r#""}}"#;
        let pad = GENERATION_BODY_LIMIT + 1 - head.len() - tail.len();
        let body = format!("{head}{}{tail}", "a".repeat(pad));
        assert_eq!(body.len(), GENERATION_BODY_LIMIT + 1, "premise: one byte over the bound");
        harness
            .script
            .lock()
            .push_back((200, vec![("x-generation-id".to_owned(), "gen-declared".to_owned())]));
        harness.generation.lock().push_back(GenerationAnswer::Fixed { status: 200, body });
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "the record still lands: {records:?}");
        let (_, fields) = served[0];
        for needle in ["generation_id=gen-declared", "lookup=\"failed\"", "provider=-"] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }

        let failed: Vec<&(tracing::Level, String)> = records
            .iter()
            .filter(|(_, fields)| fields.contains("gateway_generation_lookup_failed"))
            .collect();
        assert_eq!(failed.len(), 1, "the failed lookup logs its own error: {records:?}");
        let (_, fields) = failed[0];
        assert!(
            fields.contains("declared a body over 65536 bytes"),
            "the error names the declared bound that refused it: {fields}",
        );
    }

    /// AC6: the model-slug splice is looked up by the body's spelling, so
    /// an aliased request forwards under its alias even though the
    /// account declares a slug for the declared name.
    #[tokio::test]
    async fn an_aliased_request_forwards_without_the_declared_slug() {
        let harness = harness(Duration::ZERO).await;
        replace_with_aliased_account(&harness, true);
        harness.gateway.set_provider_routing(HashMap::from([(
            "glm-5.3-flash".to_owned(),
            ProviderRouting {
                quantizations: Some(vec!["fp8".to_owned()]),
                ..ProviderRouting::default()
            },
        )]));

        let response = post_model(&harness.client_url, "glm-flash").await;
        assert_eq!(response.status(), StatusCode::OK);
        let recorded = harness.requests.lock().first().expect("the upstream saw a request").clone();
        assert_eq!(
            recorded.body,
            r#"{"model":"glm-flash","messages":[],"provider":{"quantizations":["fp8"]}}"#,
            "the slug belongs to the declared name; the body's alias spelling forwards as sent",
        );
    }

    /// A `gen-` search across both id headers: an `x-generation-id` that
    /// is not a generation id falls through to a `gen-` `request-id`, and
    /// the lookup's URL proves which one was used.
    #[tokio::test]
    async fn a_non_gen_x_generation_id_falls_through_to_a_gen_request_id() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;
        harness.script.lock().push_back((
            200,
            vec![
                ("x-generation-id".to_owned(), "not-a-generation".to_owned()),
                ("request-id".to_owned(), "gen-from-request".to_owned()),
            ],
        ));
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the observed stream completes");
        next_call_record(&mut records).await;

        let lookups: Vec<String> = harness
            .requests
            .lock()
            .iter()
            .filter(|recorded| recorded.path_with_query.starts_with("/v1/generation"))
            .map(|recorded| recorded.path_with_query.clone())
            .collect();
        assert_eq!(
            lookups,
            vec!["/v1/generation?id=gen-from-request".to_owned()],
            "the non-generation x-generation-id falls through to the gen- request-id",
        );
        let records = forward_records(&caught);
        let served: Vec<&(tracing::Level, String)> =
            records.iter().filter(|(_, fields)| fields.contains("gateway_call_served")).collect();
        assert_eq!(served.len(), 1, "one record: {records:?}");
        let (_, fields) = served[0];
        for needle in ["generation_id=gen-from-request", "lookup=\"filled\""] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }

    /// A 200 answer that is not JSON, or JSON without a top-level `data`,
    /// fails the lookup: the record says `failed` and keeps what the
    /// stream carried.
    #[tokio::test]
    async fn a_malformed_generation_answer_fails_the_lookup() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;
        for body in ["this is not json", "{}"] {
            harness
                .script
                .lock()
                .push_back((200, vec![("x-generation-id".to_owned(), "gen-malformed".to_owned())]));
            harness
                .generation
                .lock()
                .push_back(GenerationAnswer::Fixed { status: 200, body: body.to_owned() });
            let mut response =
                post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
            assert_eq!(response.status(), StatusCode::OK);
            let (_, cut) = read_body(&mut response).await;
            assert!(!cut, "the observed stream completes");
            next_call_record(&mut records).await;

            let records = forward_records(&caught);
            let served: Vec<&(tracing::Level, String)> = records
                .iter()
                .filter(|(_, fields)| fields.contains("gateway_call_served"))
                .collect();
            let (_, fields) = served.last().expect("the record lands");
            for needle in [
                "generation_id=gen-malformed",
                "lookup=\"failed\"",
                "provider=-",
                "served_model=streamed-model",
            ] {
                assert!(
                    fields.contains(needle),
                    "{needle} missing from {fields} for answer {body:?}",
                );
            }
        }
    }

    /// **The lookup body's bound is exact.** A body of exactly the bound
    /// parses and fills the record; one byte over fails. Both answers
    /// declare their real `Content-Length`.
    #[tokio::test]
    async fn a_generation_body_at_the_bound_parses_and_one_byte_over_fails() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::CallRecordUnnamed).await;
        let make = |len: usize| {
            let head = r#"{"data":{"provider_name":"Baidu","pad":""#;
            let tail = r#""}}"#;
            format!("{head}{}{tail}", "a".repeat(len - head.len() - tail.len()))
        };
        for (len, parses) in [(GENERATION_BODY_LIMIT, true), (GENERATION_BODY_LIMIT + 1, false)] {
            let body = make(len);
            assert_eq!(body.len(), len, "premise: the answer measures exactly {len} bytes");
            harness
                .script
                .lock()
                .push_back((200, vec![("x-generation-id".to_owned(), "gen-bound".to_owned())]));
            harness.generation.lock().push_back(GenerationAnswer::Fixed { status: 200, body });
            let mut response =
                post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
            assert_eq!(response.status(), StatusCode::OK);
            let (_, cut) = read_body(&mut response).await;
            assert!(!cut, "the observed stream completes");
            next_call_record(&mut records).await;

            let records = forward_records(&caught);
            let served: Vec<&(tracing::Level, String)> = records
                .iter()
                .filter(|(_, fields)| fields.contains("gateway_call_served"))
                .collect();
            let (_, fields) = served.last().expect("the record lands");
            if parses {
                assert!(
                    fields.contains("lookup=\"filled\""),
                    "a body of exactly the bound parses: {fields}",
                );
                assert!(fields.contains("provider=Baidu"), "{fields}");
            } else {
                assert!(
                    fields.contains("lookup=\"failed\""),
                    "a body one byte over the bound is refused: {fields}",
                );
                assert!(fields.contains("provider=-"), "{fields}");
            }
        }
    }

    /// **The observer's line bound is exact.** A valid line of exactly
    /// the bound is classified and records; the one-over case is pinned
    /// by `an_unobservable_call_leaves_the_stream_untouched`.
    #[tokio::test]
    async fn an_observed_line_at_the_bound_still_records() {
        let (caught, mut records) = capture_call_records();
        let harness = harness_with_body(Duration::ZERO, StubBody::AtBoundLine).await;
        let mut response =
            post_as_cli(&format!("{}/v1/messages?beta=true", harness.client_url)).await;
        assert_eq!(response.status(), StatusCode::OK);
        let (_, cut) = read_body(&mut response).await;
        assert!(!cut, "the at-bound stream completes");
        next_call_record(&mut records).await;

        let records = forward_records(&caught);
        assert_eq!(records.len(), 1, "the at-bound line is observed and records: {records:?}");
        let (_, fields) = &records[0];
        for needle in ["served_model=at-bound", "provider=Baidu"] {
            assert!(fields.contains(needle), "{needle} missing from {fields}");
        }
    }
}
