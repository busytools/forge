//! The Socket Mode receive path: one websocket per workspace, opened with the
//! entry's app-level token, carrying Slack's user events into the same
//! delivery path the polling sweep uses.
//!
//! **Events are not replayed.** Slack delivers an event to a live connection
//! or not at all, so this path is the promptness half and the sweep stays the
//! backfill for a message it missed - a disconnected minute, a failed author
//! lookup, a rate-limited delivery - and for an edit whose message is still
//! inside the page the sweep reads. A delete or a reaction exists only in its
//! event: nothing reads one back. Nothing here advances or replaces a sweep
//! cursor.
//!
//! **A classless event learns its conversation's class from one bounded
//! `conversations.info` lookup** when the listing cache does not name it: a
//! reaction carries no channel type, and a delete's previous message often
//! does not. The learned class is remembered for the conversation, and a
//! failed lookup is remembered as failed for about a minute, so a failing
//! conversation costs no repeated calls. The lookup is not the only live
//! call an event may make: a message's author resolution spends a
//! `users.info` too.
//!
//! Every envelope is acknowledged before its event is handled: Slack closes a
//! connection whose acknowledgement is more than three seconds late, and the
//! handling includes `users.info` lookups that must not sit inside that
//! window.

use std::sync::Arc;
use std::time::{Duration, Instant};

use forge_primitives::slack::{
    SlackConversation, SlackFile, SlackMessage, SlackReaction, SlackSubscriptionTarget,
    SlackThreadOwner, ThreadAnchorClass, ThreadOwnerAnchor,
};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use tokio::sync::oneshot;
use tokio_tungstenite::tungstenite::Bytes;
use tokio_tungstenite::tungstenite::Message as WsMessage;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

use super::{
    API_ROOT, DeliveryClass, OwnIdentity, REQUEST_TIMEOUT, SlackApi, SlackDelivery, SlackError,
    SlackHistoryMessage, SlackHost, SweepCalls, covers, decode_envelope, encode_form,
    followed_parent_of, matches, mentions, owns_threads, resolve_author, retry_after_of,
    retry_delay, status_failure,
};

/// How often a quiet connection is pinged. Slack answers a protocol ping with
/// a pong, which refreshes the liveness clock.
const SOCKET_PING_INTERVAL: Duration = Duration::from_secs(30);

/// A connection with no inbound frame for this long is treated as half-open
/// and redialled. Slack pings every few seconds, so a live socket never gets
/// close.
const SOCKET_IDLE_DEADLINE: Duration = Duration::from_secs(90);

/// The first reconnect delay after a failed or ended connection.
pub(crate) const SOCKET_BACKOFF_START: Duration = Duration::from_secs(1);

/// The reconnect delay ceiling. Slack's `apps.connections.open` URLs are
/// single-use and short-lived, so a failed dial is retried from a fresh one.
pub(crate) const SOCKET_BACKOFF_CAP: Duration = Duration::from_secs(60);

/// A connection that stayed up this long resets the backoff to its floor: a
/// fast drop is a failure to escalate, a long-lived session that ends is not.
pub(crate) const SOCKET_HEALTHY_UPTIME: Duration = Duration::from_secs(30);

/// **The bound on a classless event's `conversations.info` lookup.** Its
/// own bound, not [`REQUEST_TIMEOUT`]: the delivery worker is single, and a
/// missing lookup may not hold every queued event behind a full Web API
/// request's budget. Three to five seconds is enough for one lookup; a miss
/// is a failed lookup, and the event falls back to its own shape.
pub(crate) const CLASS_LOOKUP_TIMEOUT: Duration = Duration::from_secs(4);

/// How long a failed class lookup is remembered, per (workspace,
/// conversation). A failing conversation costs no repeated calls inside the
/// window; past it the lookup is attempted again.
pub(crate) const CLASS_LOOKUP_FAILURE_TTL: Duration = Duration::from_secs(60);

/// The dial bound: a stuck `apps.connections.open` or websocket handshake
/// (no OS-level deadline) must not outlive a shutdown signal.
const SOCKET_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);

/// A spawned task that dies with its holder. The socket pump's directory
/// warm is the case: left running past the pump, it keeps spending
/// `users.conversations` calls for a workspace nothing is watching, and a
/// redial's fresh warm waits behind the stale one's single-flight lock.
struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

/// How long a redial may wait for the old connection's delivery backlog.
/// A redial never waits on it indefinitely: whatever is still queued when
/// this bound (or a shutdown) fires is dropped, and the same rules as a
/// failed handling apply - a message is backfilled by the sweep, a delete or
/// a reaction is lost.
const SOCKET_DRAIN_BOUND: Duration = SOCKET_CONNECT_TIMEOUT;

/// A workspace's rate-limit window, owned above any one connection. A 429
/// sets a deadline here; every connection's delivery worker consults it
/// before handling an event, and a redial waits at least its remainder, so
/// a fresh connection cannot spend its first acked event inside a window an
/// older connection discovered.
#[derive(Clone, Default)]
pub struct RateLimitWindow(std::sync::Arc<parking_lot::Mutex<Option<tokio::time::Instant>>>);

/// A shutdown signal that may be polled any number of times. **A oneshot
/// receiver panics if it is polled after it completed**, and every pump
/// loop polls its shutdown once per iteration - a `select!` that saw the
/// signal but took another ready branch leaves the receiver completed, and
/// the next poll would abort the pump. This wrapper remembers that it fired.
pub(crate) struct Shutdown {
    rx: oneshot::Receiver<()>,
    fired: bool,
}

impl Shutdown {
    pub(crate) fn new(rx: oneshot::Receiver<()>) -> Self {
        Self { rx, fired: false }
    }
}

impl std::future::Future for Shutdown {
    type Output = ();

    fn poll(
        mut self: std::pin::Pin<&mut Self>,
        cx: &mut std::task::Context<'_>,
    ) -> std::task::Poll<()> {
        if self.fired {
            return std::task::Poll::Ready(());
        }
        match std::future::Future::poll(std::pin::Pin::new(&mut self.rx), cx) {
            std::task::Poll::Ready(_) => {
                self.fired = true;
                std::task::Poll::Ready(())
            }
            std::task::Poll::Pending => std::task::Poll::Pending,
        }
    }
}

impl RateLimitWindow {
    pub fn new() -> Self {
        Self::default()
    }

    /// **The later deadline wins.** A second 429 with a shorter retry-after
    /// must not shorten a window Slack is still enforcing. The deadline is
    /// a tokio instant so a paused-time test sees the same clock the pump
    /// sleeps on.
    pub(crate) fn hold(&self, delay: Duration) {
        let deadline = tokio::time::Instant::now() + delay;
        let mut window = self.0.lock();
        *window = Some(window.map_or(deadline, |held| held.max(deadline)));
    }

    /// The window still open, if any.
    pub(crate) fn remaining(&self) -> Option<Duration> {
        let at = (*self.0.lock())?;
        let left = at.saturating_duration_since(tokio::time::Instant::now());
        (!left.is_zero()).then_some(left)
    }

    /// The redial delay floor: never less than the window still open.
    pub(crate) fn floor(&self, delay: Duration) -> Duration {
        self.remaining().map_or(delay, |left| left.max(delay))
    }
}

/// The message subtypes that still carry a message body worth delivering.
/// Every other subtype is a system notice - a join, a topic change, a
/// tombstone - that the sweep's history read never treats as news either.
const DELIVERED_SUBTYPES: &[&str] =
    &["thread_broadcast", "file_share", "bot_message", "me_message"];

/// The Web API call that mints a Socket Mode URL, behind a trait so the pump
/// can be driven from a test double.
#[async_trait::async_trait]
pub trait SocketApi: Send + Sync {
    /// POST `apps.connections.open` with the app-level token and answer the
    /// websocket URL it mints. The URL is single-use and short-lived.
    async fn open_connection(&self) -> Result<String, SlackError>;
}

/// The app-level credential's client. Separate from [`super::SlackClient`]
/// because the app token acts for the app rather than the user: it opens the
/// socket and can read nothing else.
pub struct SlackSocketClient {
    http: reqwest::Client,
    app_token: String,
    /// The Web API root; production is [`API_ROOT`]. A test points it at a
    /// one-shot server, since `apps.connections.open` is otherwise
    /// unreachable without the real service.
    api_root: String,
}

impl std::fmt::Debug for SlackSocketClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SlackSocketClient").finish_non_exhaustive()
    }
}

impl SlackSocketClient {
    pub fn new(http: reqwest::Client, app_token: String) -> Self {
        Self { http, app_token, api_root: API_ROOT.to_owned() }
    }

    #[cfg(test)]
    pub(crate) fn with_api_root(
        http: reqwest::Client,
        app_token: String,
        api_root: String,
    ) -> Self {
        Self { http, app_token, api_root }
    }
}

#[async_trait::async_trait]
impl SocketApi for SlackSocketClient {
    async fn open_connection(&self) -> Result<String, SlackError> {
        let method = "apps.connections.open";
        let response = self
            .http
            .post(format!("{}/{method}", self.api_root))
            .bearer_auth(&self.app_token)
            .header(reqwest::header::CONTENT_TYPE, "application/x-www-form-urlencoded")
            .body(encode_form(&[]))
            .timeout(REQUEST_TIMEOUT)
            .send()
            .await
            .map_err(|err| SlackError::Transport {
                method: method.to_owned(),
                detail: err.to_string(),
            })?;
        let status = response.status();
        if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(SlackError::RateLimited {
                method: method.to_owned(),
                retry_after: retry_delay(retry_after_of(&response)),
            });
        }
        let body = response.text().await.map_err(|err| SlackError::Transport {
            method: method.to_owned(),
            detail: err.to_string(),
        })?;
        if !status.is_success() {
            return Err(status_failure(method, status, &body));
        }
        // The envelope is decoded first, so a refusal (`ok: false`) reports
        // Slack's own error instead of failing on the missing `url` field.
        let open: serde_json::Value = decode_envelope(method, &body)?;
        let url = open.get("url").and_then(serde_json::Value::as_str).ok_or_else(|| {
            SlackError::Transport {
                method: method.to_owned(),
                detail: "apps.connections.open answered without a url".to_owned(),
            }
        })?;
        Ok(url.to_owned())
    }
}

/// One frame off the websocket. The payload is kept raw: an `events_api`
/// payload is decoded event by event, and a shape this code does not know
/// must not fail the frame.
#[derive(Debug, Deserialize)]
pub(crate) struct SocketFrame {
    #[serde(default)]
    pub envelope_id: Option<String>,
    #[serde(default, rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub payload: Option<serde_json::Value>,
    /// `disconnect` frames say why Slack is closing: `refresh_requested` is
    /// routine, `warning` means the connection is about to be replaced.
    #[serde(default)]
    pub reason: Option<String>,
}

/// The acknowledgement an envelope carries: Slack expects the same
/// `envelope_id` back, and nothing else.
pub(crate) fn ack_frame(envelope_id: &str) -> String {
    serde_json::json!({ "envelope_id": envelope_id }).to_string()
}

/// One message off an event, normalized away from the wire's optional fields.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct SocketMessage {
    pub channel: String,
    pub channel_type: Option<String>,
    pub ts: String,
    pub thread_ts: Option<String>,
    pub user: Option<String>,
    pub text: String,
    pub files: Vec<SlackFile>,
    pub edited: Option<String>,
    pub bot_name: Option<String>,
}

/// What one `events_api` envelope means to the delivery path.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum SocketEvent {
    /// A message that arrived, with its subtype handled: a plain message, a
    /// broadcast thread reply, a file share, or a bot message.
    Message(SocketMessage),
    /// An edit. The message carries the edit's own stamp in `edited`, which
    /// is what keeps a correction distinct from a re-run of the delivery it
    /// corrects.
    Changed(SocketMessage),
    /// A delete. `previous` is whatever the event still knew of the message,
    /// which is often only its ts.
    Deleted { channel: String, ts: String, previous: Option<SocketMessage> },
    /// A reaction on one message. `actor` is who reacted; the reaction is
    /// skipped when that is the token's own user.
    Reaction { channel: String, ts: String, name: String, actor: Option<String>, added: bool },
    /// A subtype or event type this path does not deliver, which is not an
    /// error: joins, topic changes and Slack's other bookkeeping arrive on
    /// the same connection.
    Ignored,
}

#[derive(Debug, Deserialize)]
struct RawEvent {
    #[serde(default, rename = "type")]
    kind: String,
    #[serde(default)]
    subtype: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    channel_type: Option<String>,
    #[serde(default)]
    user: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    ts: Option<String>,
    #[serde(default)]
    event_ts: Option<String>,
    #[serde(default)]
    thread_ts: Option<String>,
    #[serde(default)]
    deleted_ts: Option<String>,
    #[serde(default)]
    files: Vec<SlackFile>,
    #[serde(default)]
    edited: Option<RawEdited>,
    #[serde(default)]
    bot_profile: Option<RawBotProfile>,
    #[serde(default)]
    message: Option<Box<RawEvent>>,
    #[serde(default)]
    previous_message: Option<Box<RawEvent>>,
    #[serde(default)]
    reaction: Option<String>,
    #[serde(default)]
    item: Option<RawReactionItem>,
}

#[derive(Debug, Deserialize)]
struct RawEdited {
    #[serde(default)]
    ts: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawBotProfile {
    #[serde(default)]
    name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawReactionItem {
    #[serde(default, rename = "type")]
    kind: Option<String>,
    #[serde(default)]
    channel: Option<String>,
    #[serde(default)]
    ts: Option<String>,
}

fn socket_message(
    raw: &RawEvent,
    channel: Option<&str>,
    channel_type: Option<&str>,
) -> SocketMessage {
    SocketMessage {
        channel: channel.or(raw.channel.as_deref()).unwrap_or_default().to_owned(),
        channel_type: channel_type.or(raw.channel_type.as_deref()).map(str::to_owned),
        ts: raw.ts.clone().unwrap_or_default(),
        thread_ts: raw.thread_ts.clone(),
        user: raw.user.clone(),
        text: raw.text.clone().unwrap_or_default(),
        files: raw.files.clone(),
        edited: raw.edited.as_ref().and_then(|edited| edited.ts.clone()),
        bot_name: raw.bot_profile.as_ref().and_then(|profile| profile.name.clone()),
    }
}

/// Decode one event out of an `events_api` payload. A shape this path does
/// not know reads as [`SocketEvent::Ignored`], never as an error: the
/// connection carries every event type the app subscribes to, and one
/// undecodable event must not cost the events behind it.
pub(crate) fn decode_event(payload: &serde_json::Value) -> SocketEvent {
    let Some(event) = payload.get("event") else { return SocketEvent::Ignored };
    let Ok(raw) = serde_json::from_value::<RawEvent>(event.clone()) else {
        return SocketEvent::Ignored;
    };
    match raw.kind.as_str() {
        "message" => match raw.subtype.as_deref() {
            Some("message_changed") => {
                let Some(changed) = raw.message.as_deref() else { return SocketEvent::Ignored };
                let mut message =
                    socket_message(changed, raw.channel.as_deref(), raw.channel_type.as_deref());
                // The edit stamp is the changed message's own `edited.ts`;
                // an event without one still names a new version, so the
                // event's stamp stands in rather than leaving the
                // correction indistinguishable from the original delivery.
                if message.edited.is_none() {
                    message.edited.clone_from(&raw.event_ts);
                }
                SocketEvent::Changed(message)
            }
            Some("message_deleted") => {
                let Some(ts) = raw.deleted_ts.clone() else { return SocketEvent::Ignored };
                let previous = raw.previous_message.as_deref().map(|previous| {
                    socket_message(previous, raw.channel.as_deref(), raw.channel_type.as_deref())
                });
                SocketEvent::Deleted {
                    channel: raw.channel.clone().unwrap_or_default(),
                    ts,
                    previous,
                }
            }
            Some(subtype) if !DELIVERED_SUBTYPES.contains(&subtype) => SocketEvent::Ignored,
            _ => SocketEvent::Message(socket_message(
                &raw,
                raw.channel.as_deref(),
                raw.channel_type.as_deref(),
            )),
        },
        "reaction_added" | "reaction_removed" => {
            let Some(item) = raw.item.as_ref() else { return SocketEvent::Ignored };
            if item.kind.as_deref() != Some("message") {
                return SocketEvent::Ignored;
            }
            let (Some(channel), Some(ts), Some(name)) =
                (item.channel.clone(), item.ts.clone(), raw.reaction.clone())
            else {
                return SocketEvent::Ignored;
            };
            SocketEvent::Reaction {
                channel,
                ts,
                name,
                actor: raw.user.clone(),
                added: raw.kind == "reaction_added",
            }
        }
        _ => SocketEvent::Ignored,
    }
}

/// The next reconnect delay: the floor once a session proved healthy,
/// otherwise double up to the cap, with jitter so a fleet of workspaces
/// does not redial in lockstep. `entropy` is any changing number; the pump
/// passes the clock's subsecond nanos.
pub(crate) fn next_socket_backoff(current: Duration, healthy: bool, entropy: u64) -> Duration {
    if healthy {
        // The reset is jittered too: an exact floor would redial every
        // healthy workspace in lockstep after a shared outage.
        return jittered(SOCKET_BACKOFF_START, entropy);
    }
    jittered((current * 2).min(SOCKET_BACKOFF_CAP), entropy)
}

/// `delay` moved by up to twenty percent either way, never below the
/// starting delay: a redial that lands on the same second as every other
/// workspace's is what the jitter is for.
fn jittered(delay: Duration, entropy: u64) -> Duration {
    let millis = u64::try_from(delay.as_millis()).unwrap_or(u64::MAX);
    let span = millis / 5;
    let offset = if span == 0 { 0 } else { entropy % (span.saturating_mul(2).saturating_add(1)) };
    let floor = u64::try_from(SOCKET_BACKOFF_START.as_millis()).unwrap_or(u64::MAX);
    // The jitter moves below the escalated value as often as above it, and
    // never past the cap: the cap is a ceiling, not a midpoint.
    let cap = u64::try_from(SOCKET_BACKOFF_CAP.as_millis()).unwrap_or(u64::MAX);
    Duration::from_millis(millis.saturating_sub(span).saturating_add(offset).min(cap).max(floor))
}

/// Whether a connection that last heard from Slack at `last_activity` has
/// gone silent past [`SOCKET_IDLE_DEADLINE`].
fn socket_idle(last_activity: Instant, now: Instant) -> bool {
    now.saturating_duration_since(last_activity) > SOCKET_IDLE_DEADLINE
}

/// A changing number for the backoff jitter: the clock's subsecond nanos.
pub(crate) fn socket_entropy() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::SystemTime::UNIX_EPOCH)
        .map(|now| u64::from(now.subsec_nanos()))
        .unwrap_or_default()
}

/// **The event path's author lookup is bounded.** The delivery worker is
/// single, and a `users.info` that hangs must cost the display name, not the
/// delivery: the lookup gets [`CLASS_LOOKUP_TIMEOUT`], and a miss leaves the
/// author empty. A 429 still propagates, so the pump's window opens.
///
/// **A timeout warns once per author**, the same line the resolve error arm
/// owns: a hung `users.info` is forge's own problem, and a persistent one
/// would otherwise say so for every event from the same author.
async fn resolve_event_author(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    conversation: &str,
    history: &SlackHistoryMessage,
    own: &mut OwnIdentity<'_>,
    calls: &mut SweepCalls,
) -> Result<Option<String>, SlackError> {
    let lookup = tokio::time::timeout(
        CLASS_LOOKUP_TIMEOUT,
        resolve_author(host, api, workspace, history, own, calls),
    )
    .await;
    if let Ok(result) = lookup {
        return result;
    }
    if let Some(user) = history.user.as_deref() {
        if host.first_author_failure(workspace, user) {
            tracing::warn!(
                target: "forge_tools::slack",
                event_name = "slack_author_lookup_timed_out",
                workspace,
                conversation,
                user,
                "an event's author lookup timed out; the delivery carries no display name",
            );
        } else {
            tracing::debug!(
                target: "forge_tools::slack",
                event_name = "slack_author_lookup_timed_out",
                workspace,
                conversation,
                user,
                "an event's author lookup is still timing out",
            );
        }
    }
    Ok(None)
}

/// One destination an event goes to, with every anchor a delivered reply
/// should add for it.
struct Target {
    owner: SlackThreadOwner,
    /// The watch class the pass or event matched the destination under: the
    /// snapshot the claim records, never a live subscription read.
    class: DeliveryClass,
    /// One anchor per subscription that owns threads. **A target carries
    /// them all**: two subscriptions for one owner both matched by an event
    /// each anchor the row, and keeping one would drop the other's reason
    /// to deliver. A target from a followed-row fallback carries none: its
    /// row already has the anchors that put it there.
    anchors: Vec<ThreadOwnerAnchor>,
}

fn push_target(
    targets: &mut Vec<Target>,
    owner: SlackThreadOwner,
    class: DeliveryClass,
    anchors: Vec<ThreadOwnerAnchor>,
) {
    if let Some(existing) = targets.iter_mut().find(|target| target.owner == owner) {
        // The class of the first match stands. Every event-path call site
        // passes a non-recording class (Single or MentionsOnly), so a
        // target matched twice is non-recording either way.
        for anchor in anchors {
            if !existing.anchors.contains(&anchor) {
                existing.anchors.push(anchor);
            }
        }
        return;
    }
    targets.push(Target { owner, class, anchors });
}

/// The token user's identity for one event, with any name the host already
/// resolved. Seeding it is what keeps an own-authored event from spending an
/// `auth.test` call: without it every message the user types in Slack would
/// ask who they are.
fn own_identity<'a>(host: &dyn SlackHost, workspace: &str, user_id: &'a str) -> OwnIdentity<'a> {
    let name = host.user_name(workspace, user_id).filter(|name| !name.is_empty());
    OwnIdentity { id: user_id, asked: name.is_some(), name }
}

/// The conversation as an event names it. A listing entry would carry the
/// display name and, for a DM, the partner; matching needs only the id and
/// the class.
fn event_conversation(channel: &str, channel_type: Option<&str>) -> SlackConversation {
    SlackConversation {
        id: channel.to_owned(),
        name: None,
        is_channel: false,
        is_private: false,
        is_im: channel_type == Some("im"),
        is_mpim: channel_type == Some("mpim"),
        is_archived: false,
        user: None,
        purpose: None,
        topic: None,
    }
}

/// The conversation as the directory names it, with the display label the
/// block's header carries: the directory's name, a DM's partner id, or the
/// raw conversation id when the directory cannot name it. **The class comes
/// from here for events that do not carry one**: a reaction's item names a
/// channel and a ts and nothing else, so this is the only place its DM class
/// can come from. The third element says whether the class is actually
/// known - the listing, the learned-class memory, the event's own channel
/// type, or a successful lookup - because an unknown class must not be
/// treated as a channel.
///
/// **A classless event whose conversation nothing names spends one bounded
/// `conversations.info` lookup and learns the class for good.** The lookup
/// is one live Slack call an event may make - a message's author resolution
/// spends a `users.info` too - and its bound is [`CLASS_LOOKUP_TIMEOUT`],
/// not [`REQUEST_TIMEOUT`]: the delivery worker is single and a missing
/// lookup may not hold the queue behind a full request. A fill-wait was the
/// alternative and it guessed at a walk's timing. **A classification
/// failure is negatively cached per (workspace, conversation) for
/// [`CLASS_LOOKUP_FAILURE_TTL`]**, so a failing conversation costs no
/// repeated calls; the event is handled with its own shape and the first
/// failure is reported per workspace, because the notice it could not
/// classify is the news. **A 429 is not one of those failures**: it is not
/// cached (the workspace's rate-limit window is its backoff), it does not
/// take the fallback shape, and the event is dropped - handed up so the
/// pump's workspace-wide window opens, exactly as for any other event-path
/// call.
async fn directory_conversation(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    channel: &str,
    channel_type: Option<&str>,
    calls: &mut SweepCalls,
    event_kind: &str,
) -> Result<(SlackConversation, String, bool), SlackError> {
    let label = |found: &SlackConversation| {
        found.name.clone().or_else(|| found.user.clone()).unwrap_or_else(|| channel.to_owned())
    };
    let cached = host
        .list_conversations_live(workspace)
        .and_then(|walk| walk.conversations.into_iter().find(|held| held.id == channel))
        .or_else(|| host.conversation_class(workspace, channel));
    if let Some(found) = cached {
        let label = label(&found);
        return Ok((found, label, true));
    }
    let fallback = event_conversation(channel, channel_type);
    if channel_type.is_some() {
        // The event states the class itself; nothing to look up.
        return Ok((fallback, channel.to_owned(), true));
    }
    if host.class_lookup_failed_recently(workspace, channel) {
        // The negative cache: a conversation whose lookup just failed costs
        // no second call inside the window.
        return Ok((fallback, channel.to_owned(), false));
    }
    calls.conversation_info += 1;
    let lookup = tokio::time::timeout(CLASS_LOOKUP_TIMEOUT, api.conversation_info(channel)).await;
    match lookup {
        Ok(Ok(found)) => {
            let label = label(&found);
            host.remember_conversation_class(workspace, found.clone());
            Ok((found, label, true))
        }
        Ok(Err(error @ SlackError::RateLimited { retry_after, .. })) => {
            // **A throttle is not a classification failure.** It is not
            // cached (the workspace's rate-limit window is its backoff), no
            // fallback is used, and the event is dropped - handed up so the
            // pump's window opens, as for any other event-path call; the
            // sweep backfills a message. It gets its own record, so the
            // classification-failure line keeps meaning what it says.
            report_class_lookup_throttled(host, workspace, channel, event_kind, retry_after);
            Err(error)
        }
        Ok(Err(error)) => {
            host.remember_class_lookup_failure(workspace, channel);
            report_class_lookup_failure(host, workspace, channel, event_kind, &error);
            Ok((fallback, channel.to_owned(), false))
        }
        Err(_) => {
            let error = SlackError::Transport {
                method: "conversations.info".to_owned(),
                detail: "the class lookup timed out".to_owned(),
            };
            host.remember_class_lookup_failure(workspace, channel);
            report_class_lookup_failure(host, workspace, channel, event_kind, &error);
            Ok((fallback, channel.to_owned(), false))
        }
    }
}

/// **A throttled class lookup is its own record.** The event is dropped (no
/// fallback ran) and the throttle is not a classification failure, so it
/// must not read as one: it takes its own once-per-workspace mark and
/// names the workspace, conversation, event kind and retry-after. A repeat
/// is debug, not a warning per event.
fn report_class_lookup_throttled(
    host: &dyn SlackHost,
    workspace: &str,
    conversation: &str,
    event_kind: &str,
    retry_after: Duration,
) {
    if host.first_sweep_mark_failure(workspace, "socket", "class-lookup-throttle") {
        tracing::warn!(
            target: "forge_tools::slack::throttle",
            event_name = "slack_event_class_lookup_throttled",
            workspace,
            conversation,
            event_kind,
            retry_after_secs = retry_after.as_secs(),
            "a classless event's conversation lookup was rate limited; the event is dropped and \
             the workspace's window is held",
        );
    } else {
        tracing::debug!(
            target: "forge_tools::slack::throttle",
            event_name = "slack_event_class_lookup_throttled",
            workspace,
            conversation,
            event_kind,
            retry_after_secs = retry_after.as_secs(),
            "a classless event's conversation lookup is still rate limited",
        );
    }
}

/// **A failed class lookup is visible once per workspace.** The notice the
/// event carried is the news, and the fallback shape may misclassify it; a
/// debug line is invisible in a default install, so the first failure warns
/// with the conversation and the event kind, and later ones repeat at debug.
/// **A throttle is not one of these failures**: it has its own record, the
/// event is dropped rather than falling back, and it never takes this mark.
fn report_class_lookup_failure(
    host: &dyn SlackHost,
    workspace: &str,
    conversation: &str,
    event_kind: &str,
    error: &SlackError,
) {
    if host.first_sweep_mark_failure(workspace, "socket", "class-lookup") {
        tracing::warn!(
            target: "forge_tools::slack::socket",
            event_name = "slack_event_class_lookup_failed",
            workspace,
            conversation,
            event_kind,
            %error,
            "a classless event's conversation lookup failed; it is handled with the event's own \
             shape",
        );
    } else {
        tracing::debug!(
            target: "forge_tools::slack::socket",
            event_name = "slack_event_class_lookup_failed",
            workspace,
            conversation,
            event_kind,
            %error,
            "a classless event's conversation lookup still fails",
        );
    }
}

/// The destinations an event message goes to: the subscriptions that want
/// it, the mention subscribers when it names the user, and - for a reply -
/// the followed thread's owners and participants.
fn event_targets(
    host: &dyn SlackHost,
    workspace: &str,
    conversation: &SlackConversation,
    message: &SocketMessage,
    user_id: &str,
) -> Vec<Target> {
    let subscriptions = host.subscriptions(workspace);
    let own_post = |ts: &str, owner: &SlackThreadOwner| {
        host.own_post_by(workspace, &conversation.id, ts, owner)
    };
    let mut targets = Vec::new();
    for subscription in &subscriptions {
        if matches(subscription, conversation, &message.text, &message.ts, user_id, &own_post) {
            // **An event carries one message, not the thread's run.** Its
            // earlier replies may have been missed while the socket was
            // down, and the walk is the only path to them; recording this
            // reply's high-water would hide them for good.
            let owns = owns_threads(subscription, conversation);
            let anchors = if owns {
                vec![super::subscribed_anchor(subscription, ThreadAnchorClass::AllWatch)]
            } else {
                Vec::new()
            };
            push_target(
                &mut targets,
                SlackThreadOwner {
                    project: subscription.project.clone(),
                    team_role: subscription.team_role.clone(),
                },
                DeliveryClass::Single,
                anchors,
            );
        }
    }
    // A mention event is the search sweep's hit arriving immediately: every
    // mention subscriber gets it, and the thread it names is followed the
    // same way the mention path follows a search hit. It matched because it
    // named him, so it stamps no thread high-water.
    if mentions(&message.text, user_id) {
        for subscription in &subscriptions {
            if matches!(subscription.target, SlackSubscriptionTarget::Mentions) {
                push_target(
                    &mut targets,
                    SlackThreadOwner {
                        project: subscription.project.clone(),
                        team_role: subscription.team_role.clone(),
                    },
                    DeliveryClass::MentionsOnly,
                    vec![super::subscribed_anchor(subscription, ThreadAnchorClass::Probe)],
                );
            }
        }
    }
    // A reply in a followed thread reaches the sessions that own or joined
    // it, whether or not a subscription still covers the conversation. The
    // row's destinations want every reply, but this event carries one: the
    // walk remains the path to the thread's earlier replies.
    if let Some(parent) = message.thread_ts.as_deref()
        && parent != message.ts
        && let Some(row) = host
            .followed_threads(workspace, &conversation.id)
            .into_iter()
            .find(|row| row.parent_ts == parent)
    {
        for owner in row.owners.into_iter().chain(row.participants) {
            // No anchor: the row already has the anchors that put it here.
            push_target(&mut targets, owner, DeliveryClass::Single, Vec::new());
        }
    }
    // A session that posted through forge still receives everyone else's
    // words, but not its own echoed back.
    targets.retain(|target| {
        !host.own_post_by(workspace, &conversation.id, &message.ts, &target.owner)
    });
    targets
}

/// **His own post in an unwatched channel seeds a followed thread
/// (#3192.4).** No subscription covers the conversation, so the pass skips
/// it: the directory names the conversation, but with nothing subscribing
/// to it there is no reason to read its history, and no followed row to
/// walk its threads. The event is the one place it is visible, and his
/// reply carries `thread_ts`; the thread is followed for the sessions that
/// asked to be told about his involvement (the Mentions class, the same
/// owners the polling probe follows threads for). A forge post is skipped:
/// the post path anchors a thread under the seat that posted, and the
/// polling probe covers the Mentions owners' reach.
fn seed_own_thread_follow(
    host: &dyn SlackHost,
    workspace: &str,
    conversation: &SlackConversation,
    message: &SocketMessage,
    user_id: &str,
    classified: bool,
) {
    let Some(parent) = message.thread_ts.as_deref() else { return };
    // **Only a positively classified CHANNEL seeds.** A DM thread's delivery
    // rule is the DM class, not a followed row under the Mentions owners: a
    // seed there would hand later DM replies to projects that never asked
    // for them. An unknown class is not a channel either - the event's own
    // shape is the only authority when the directory has not named it.
    if !classified || conversation.is_im || conversation.is_mpim {
        return;
    }
    if message.user.as_deref() != Some(user_id)
        || parent == message.ts
        || host.own_post_any(workspace, &conversation.id, &message.ts)
    {
        return;
    }
    let subscriptions = host.subscriptions(workspace);
    if subscriptions.iter().any(|subscription| covers(subscription, conversation)) {
        return;
    }
    for subscription in &subscriptions {
        if matches!(subscription.target, SlackSubscriptionTarget::Mentions) {
            host.follow_thread_anchored(
                workspace,
                &conversation.id,
                parent,
                super::subscribed_anchor(subscription, ThreadAnchorClass::Seed),
                &message.ts,
            );
        }
    }
}

/// Whether this answer handed the block to a destination now. A park or a
/// routed prompt holds it for a prompt that will read it, and a synchronous
/// consumer takes it on the spot; an already-delivered answer (an empty
/// `dispatched`) is not a hand-off now, and a failure is none at all.
fn handed_now(answer: &SlackDelivery) -> bool {
    match answer {
        SlackDelivery::Committed { dispatched } => !dispatched.is_empty(),
        SlackDelivery::Held { .. } => true,
        SlackDelivery::Failed => false,
    }
}

/// Hand one event message to every destination, and follow the thread for
/// the destinations whose rule asks for it.
async fn deliver_event_message(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    message: SocketMessage,
    calls: &mut SweepCalls,
) -> Result<usize, SlackError> {
    let user_id = host.user_id(workspace).unwrap_or_default();
    if user_id.is_empty() {
        // The id is what a mention matches on; without it the mention half
        // would silently deliver nothing. The host retries the identity in
        // the background, and the sweep backfills what this skip misses.
        return Ok(0);
    }
    // A post this process is still making has not been ledgered yet, and its
    // echo would otherwise reach the poster as news. The sweep skips the
    // conversation for the tick for the same reason and reads it later.
    if host.post_in_flight(workspace, &message.channel).is_some() {
        return Ok(0);
    }
    // The directory names the conversation's class as well as its label: a
    // `message_changed` event can arrive without a `channel_type`, and a DM
    // edit must still match the DM class. A classless one costs one lookup.
    let kind = if message.edited.is_some() { "edit" } else { "message" };
    let (conversation, label, classified) = directory_conversation(
        host,
        api,
        workspace,
        &message.channel,
        message.channel_type.as_deref(),
        calls,
        kind,
    )
    .await?;
    // A post addressed by a DM partner is marked under that user id until it
    // resolves, so the channel-only check above cannot see it. The directory
    // names the partner, which closes the echo window for a DM.
    if conversation
        .user
        .as_deref()
        .is_some_and(|partner| host.post_in_flight(workspace, partner).is_some())
    {
        return Ok(0);
    }
    let targets = event_targets(host, workspace, &conversation, &message, &user_id);
    if targets.is_empty() {
        // **The one event with no destination can still leave work behind.**
        // His own reply in a conversation nothing watches anchors the thread
        // for the sessions that asked to hear about his involvement, so its
        // later replies have a row to reach. Nothing is delivered here, so
        // the count stays zero.
        seed_own_thread_follow(host, workspace, &conversation, &message, &user_id, classified);
        return Ok(0);
    }
    let history = SlackHistoryMessage {
        ts: message.ts.clone(),
        user: message.user.clone(),
        text: message.text.clone(),
        thread_ts: message.thread_ts.clone(),
        reply_count: 0,
        bot_name: message.bot_name.clone(),
        parent_user_id: None,
        latest_reply: None,
        edited: message.edited.clone(),
        files: message.files.clone(),
    };
    let mut own = own_identity(host, workspace, &user_id);
    let author =
        resolve_event_author(host, api, workspace, &message.channel, &history, &mut own, calls)
            .await?;
    let slack_message = SlackMessage {
        workspace: workspace.to_owned(),
        conversation: message.channel.clone(),
        conversation_label: label,
        ts: message.ts.clone(),
        thread_ts: message.thread_ts.clone(),
        user: message.user.clone(),
        author,
        text: message.text.clone(),
        parent_user_id: None,
        latest_reply: None,
        edited: message.edited.clone(),
        files: message.files.clone(),
        deleted: false,
        reaction: None,
    };
    let parent = followed_parent_of(&history);
    let mut handed_count = 0;
    for target in targets {
        let handed = host.deliver(
            &target.owner.project,
            target.owner.team_role.as_deref(),
            std::slice::from_ref(&slack_message),
            target.class,
            // A single event message holds no whole-thread read, so it
            // carries no outstanding corrections and settles none.
            &[],
        );
        // **The anchor is written for every answer but a failure.** It
        // records that the subscription follows the thread, not that this
        // message was handed over: a parked or routed block holds the
        // message in flight and the sweep re-offers it, while a reply to a
        // parent outside the newest history page has no other path into the
        // walk (#3284, judge L1). A Failed answer anchors nothing this pass;
        // the sweep re-runs the message.
        if !matches!(handed, SlackDelivery::Failed)
            && let Some(parent_ts) = parent.as_deref()
        {
            for anchor in target.anchors {
                host.follow_thread_anchored(
                    workspace,
                    &message.channel,
                    parent_ts,
                    anchor,
                    &message.ts,
                );
            }
        }
        if handed_now(&handed) {
            handed_count += 1;
        }
    }
    // A mention pulls the session into the conversation, exactly as the
    // search path does - but never on forge's own words, which is what the
    // ledger refuses here.
    if mentions(&message.text, &user_id)
        && !host.own_post_any(workspace, &message.channel, &message.ts)
    {
        host.auto_subscribe(workspace, &slack_message);
    }
    Ok(handed_count)
}

/// A deleted message is a notice about a `ts`: deliver it to whoever would
/// have received the message itself.
async fn deliver_event_deleted(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    channel: &str,
    ts: &str,
    previous: Option<SocketMessage>,
    calls: &mut SweepCalls,
) -> Result<usize, SlackError> {
    let user_id = host.user_id(workspace).unwrap_or_default();
    if user_id.is_empty() {
        return Ok(0);
    }
    let channel_type = previous.as_ref().and_then(|message| message.channel_type.clone());
    let text = previous.as_ref().map(|message| message.text.as_str()).unwrap_or_default();
    let notice = SocketMessage {
        channel: channel.to_owned(),
        channel_type: channel_type.clone(),
        ts: ts.to_owned(),
        thread_ts: previous.as_ref().and_then(|message| message.thread_ts.clone()),
        user: previous.as_ref().and_then(|message| message.user.clone()),
        text: text.to_owned(),
        files: Vec::new(),
        edited: None,
        bot_name: None,
    };
    let (conversation, label, _) = directory_conversation(
        host,
        api,
        workspace,
        channel,
        channel_type.as_deref(),
        calls,
        "delete",
    )
    .await?;
    let targets = event_targets(host, workspace, &conversation, &notice, &user_id);
    if targets.is_empty() {
        return Ok(0);
    }
    let history = SlackHistoryMessage {
        ts: ts.to_owned(),
        user: notice.user.clone(),
        text: notice.text.clone(),
        thread_ts: notice.thread_ts.clone(),
        reply_count: 0,
        bot_name: None,
        parent_user_id: None,
        latest_reply: None,
        edited: None,
        files: Vec::new(),
    };
    let mut own = own_identity(host, workspace, &user_id);
    let author =
        resolve_event_author(host, api, workspace, channel, &history, &mut own, calls).await?;
    let slack_message = SlackMessage {
        workspace: workspace.to_owned(),
        conversation: channel.to_owned(),
        conversation_label: label,
        ts: ts.to_owned(),
        thread_ts: notice.thread_ts,
        user: notice.user,
        author,
        text: notice.text,
        parent_user_id: None,
        latest_reply: None,
        edited: None,
        files: Vec::new(),
        deleted: true,
        reaction: None,
    };
    let mut handed_count = 0;
    for target in targets {
        let handed = host.deliver(
            &target.owner.project,
            target.owner.team_role.as_deref(),
            std::slice::from_ref(&slack_message),
            target.class,
            &[],
        );
        if handed_now(&handed) {
            handed_count += 1;
        }
    }
    Ok(handed_count)
}

/// A reaction is a notice about a `ts` too, delivered to the conversation's
/// subscribers. The token's own reactions are skipped: they are the user's
/// act, and forge's own react tool posts as the user.
async fn deliver_event_reaction(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    channel: &str,
    ts: &str,
    name: &str,
    actor: Option<&str>,
    added: bool,
    calls: &mut SweepCalls,
) -> Result<usize, SlackError> {
    let user_id = host.user_id(workspace).unwrap_or_default();
    if user_id.is_empty() || actor == Some(user_id.as_str()) {
        return Ok(0);
    }
    let notice = SocketMessage {
        channel: channel.to_owned(),
        channel_type: None,
        ts: ts.to_owned(),
        thread_ts: None,
        user: actor.map(str::to_owned),
        text: String::new(),
        files: Vec::new(),
        edited: None,
        bot_name: None,
    };
    // A reaction's item names no channel type, so the directory supplies the
    // DM class the DM subscription matches on; a miss costs one lookup.
    let (conversation, label, _) =
        directory_conversation(host, api, workspace, channel, None, calls, "reaction").await?;
    let targets = event_targets(host, workspace, &conversation, &notice, &user_id);
    if targets.is_empty() {
        return Ok(0);
    }
    let history = SlackHistoryMessage {
        ts: ts.to_owned(),
        user: notice.user.clone(),
        text: String::new(),
        thread_ts: None,
        reply_count: 0,
        bot_name: None,
        parent_user_id: None,
        latest_reply: None,
        edited: None,
        files: Vec::new(),
    };
    let mut own = own_identity(host, workspace, &user_id);
    let author =
        resolve_event_author(host, api, workspace, channel, &history, &mut own, calls).await?;
    let slack_message = SlackMessage {
        workspace: workspace.to_owned(),
        conversation: channel.to_owned(),
        conversation_label: label,
        ts: ts.to_owned(),
        thread_ts: None,
        user: notice.user,
        author,
        text: String::new(),
        parent_user_id: None,
        latest_reply: None,
        edited: None,
        files: Vec::new(),
        deleted: false,
        reaction: Some(SlackReaction { name: name.to_owned(), added }),
    };
    let mut handed_count = 0;
    for target in targets {
        let handed = host.deliver(
            &target.owner.project,
            target.owner.team_role.as_deref(),
            std::slice::from_ref(&slack_message),
            target.class,
            &[],
        );
        if handed_now(&handed) {
            handed_count += 1;
        }
    }
    Ok(handed_count)
}

/// Route one decoded event into the delivery path. The count is how many
/// destinations were handed the event now (a park or a routed prompt
/// counts; an already-delivered duplicate does not), for the debug
/// record. Test-only: the pump calls [`handle_event_with_calls`] so the
/// socket path reports its calls.
#[cfg(test)]
pub(crate) async fn handle_event(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    event: SocketEvent,
) -> Result<usize, SlackError> {
    let mut calls = SweepCalls::default();
    handle_event_with_calls(host, api, workspace, event, &mut calls).await
}

/// `handle_event` with the pass's call record supplied by the caller, so
/// the socket path reports the same meter the sweeps do even when handling
/// fails partway.
async fn handle_event_with_calls(
    host: &dyn SlackHost,
    api: &dyn SlackApi,
    workspace: &str,
    event: SocketEvent,
    calls: &mut SweepCalls,
) -> Result<usize, SlackError> {
    match event {
        SocketEvent::Message(message) | SocketEvent::Changed(message) => {
            deliver_event_message(host, api, workspace, message, calls).await
        }
        SocketEvent::Deleted { channel, ts, previous } => {
            deliver_event_deleted(host, api, workspace, &channel, &ts, previous, calls).await
        }
        SocketEvent::Reaction { channel, ts, name, actor, added } => {
            deliver_event_reaction(
                host,
                api,
                workspace,
                &channel,
                &ts,
                &name,
                actor.as_deref(),
                added,
                calls,
            )
            .await
        }
        SocketEvent::Ignored => Ok(0),
    }
}

/// How a pumped connection ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FrameOutcome {
    /// Shutdown fired: the pump exits.
    Stop,
    /// The connection ended for the named reason: redial with backoff.
    Reconnect(&'static str),
}

/// One websocket write, bounded: a peer that has stopped reading must not
/// hold the pump past Slack's ack deadline or the idle check.
async fn send_frame<S>(sink: &mut S, message: WsMessage) -> Result<(), ()>
where
    S: futures::Sink<WsMessage> + Unpin,
{
    match tokio::time::timeout(SOCKET_SEND_TIMEOUT, sink.send(message)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) | Err(_) => Err(()),
    }
}

/// Acknowledge one envelope. A write that cannot complete is the connection
/// ending, not a reason to keep reading: the caller redials.
async fn ack_envelope<S>(sink: &mut S, envelope_id: &str) -> Result<(), FrameOutcome>
where
    S: futures::Sink<WsMessage> + Unpin,
{
    send_frame(sink, WsMessage::Text(ack_frame(envelope_id).into()))
        .await
        .map_err(|()| FrameOutcome::Reconnect("ack failed"))
}

/// How many decoded events may wait for the delivery worker. The queue fills
/// only while a handling call is slow; an event that arrives at a full queue
/// is dropped, which is the same outcome as a failed handling - the sweep
/// backfills a message and a notice is lost.
const SOCKET_EVENT_QUEUE: usize = 64;

/// How long one websocket write may take before the connection is treated as
/// dead. **Under Slack's three-second ack deadline**: a write that cannot
/// complete in this window is abandoned before the deadline, and the
/// connection redials.
const SOCKET_SEND_TIMEOUT: Duration = Duration::from_secs(2);

/// Handle decoded events off the read loop, so an ack or a pong never waits
/// on a `users.info` call or a delivery. A classless notice pays one
/// bounded `conversations.info` lookup inside its own handling; nothing
/// waits here for a listing to fill.
pub(crate) async fn deliver_events(
    host: Arc<dyn SlackHost>,
    api: Arc<dyn SlackApi>,
    workspace: String,
    window: RateLimitWindow,
    mut events: tokio::sync::mpsc::Receiver<SocketEvent>,
) {
    while let Some(event) = events.recv().await {
        // **The 429 window belongs to the workspace, not to this worker.**
        // It lives in `window`, which the supervisor owns across
        // connections, so a redial cannot spend its first event inside a
        // window an older connection discovered. **The wait re-reads the
        // window after each sleep**: a second, longer 429 landing while
        // this worker sleeps must extend the wait, not leave it waking
        // inside a window Slack is still enforcing.
        while let Some(delay) = window.remaining() {
            tokio::time::sleep(delay).await;
        }
        let mut calls = SweepCalls::default();
        let started = Instant::now();
        let result =
            handle_event_with_calls(host.as_ref(), api.as_ref(), &workspace, event, &mut calls)
                .await;
        let rate_limited = match &result {
            Err(SlackError::RateLimited { retry_after, .. }) => Some(*retry_after),
            _ => None,
        };
        if let Some(delay) = rate_limited {
            window.hold(delay);
        }
        // The socket's Web API calls go through the same budget record the
        // sweeps write, so the operator reads one meter for every path.
        calls.report_socket(&workspace, rate_limited);
        match result {
            Ok(handed) if handed > 0 => {
                // `handle_ms` is the frame-read-to-delivery span: the ack is
                // already sent, and the sweep is not in this path at all.
                tracing::debug!(
                    target: "forge_tools::slack::socket",
                    workspace = %workspace,
                    handed,
                    handle_ms =
                        u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "slack event handed",
                );
            }
            Ok(_) => {}
            // Events are not replayed after a disconnect, and this one was
            // already acked. A message the sweep can read from history comes
            // back on its clock, and an edit whose message is still inside
            // the sweep's page too; a delete or a reaction is only in this
            // event, so the record is its whole trace.
            Err(error) => {
                // One warning per workspace per process: a failing
                // `users.info` would otherwise warn on every event.
                if host.first_sweep_mark_failure(&workspace, "socket", "event-failed") {
                    tracing::warn!(
                        target: "forge_tools::slack::socket",
                        event_name = "slack_socket_event_failed",
                        workspace = %workspace,
                        %error,
                        "handling a Slack event failed; a message is backfilled by the sweep, a \
                         notice is lost",
                    );
                } else {
                    tracing::debug!(
                        target: "forge_tools::slack::socket",
                        event_name = "slack_socket_event_failed",
                        workspace = %workspace,
                        %error,
                        "handling a Slack event still fails; the record stays at debug",
                    );
                }
            }
        }
    }
}

/// Forward frames until shutdown, a read error/close, a `disconnect` frame,
/// or a dead path (no inbound frame within [`SOCKET_IDLE_DEADLINE`]). Acks
/// and pongs are written from this loop alone; events are handed to
/// [`deliver_events`] so handling can never delay them.
async fn pump_frames(
    ws: WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>,
    host: Arc<dyn SlackHost>,
    api: Arc<dyn SlackApi>,
    workspace: String,
    window: RateLimitWindow,
    shutdown: &mut Shutdown,
) -> FrameOutcome {
    let (mut sink, mut frames) = ws.split();
    let (events_tx, events_rx) = tokio::sync::mpsc::channel::<SocketEvent>(SOCKET_EVENT_QUEUE);
    let mut worker = tokio::spawn(deliver_events(
        Arc::clone(&host),
        Arc::clone(&api),
        workspace.clone(),
        window,
        events_rx,
    ));
    let mut ping = tokio::time::interval(SOCKET_PING_INTERVAL);
    // The first tick fires immediately; drop it so pings pace from now.
    ping.tick().await;
    let mut last_activity = Instant::now();
    let outcome = loop {
        tokio::select! {
            () = &mut *shutdown => break FrameOutcome::Stop,
            _ = ping.tick() => {
                if send_frame(&mut sink, WsMessage::Ping(Bytes::new())).await.is_err() {
                    break FrameOutcome::Reconnect("ping failed");
                }
                if socket_idle(last_activity, Instant::now()) {
                    tracing::warn!(
                        target: "forge_tools::slack::socket",
                        event_name = "slack_socket_idle",
                        workspace = %workspace,
                        idle_secs = SOCKET_IDLE_DEADLINE.as_secs(),
                        "the Slack socket went silent; redialling",
                    );
                    break FrameOutcome::Reconnect("idle");
                }
            }
            frame = frames.next() => match frame {
                Some(Ok(WsMessage::Text(text))) => {
                    last_activity = Instant::now();
                    let frame: SocketFrame = match serde_json::from_str(text.as_str()) {
                        Ok(frame) => frame,
                        Err(error) => {
                            tracing::debug!(
                                target: "forge_tools::slack::socket",
                                workspace = %workspace,
                                %error,
                                "skipping an unreadable Slack socket frame",
                            );
                            continue;
                        }
                    };
                    // **The acknowledgement goes first, before the event is
                    // even queued.** Slack closes a connection whose envelope
                    // is unacknowledged after three seconds.
                    if let Some(envelope_id) = frame.envelope_id.as_deref()
                        && let Err(outcome) = ack_envelope(&mut sink, envelope_id).await
                    {
                        break outcome;
                    }
                    match frame.kind.as_str() {
                        "hello" => {
                            tracing::info!(
                                target: "forge_tools::slack::socket",
                                event_name = "slack_socket_hello",
                                workspace = %workspace,
                                "the Slack socket is open",
                            );
                        }
                        "disconnect" => {
                            let reason = frame.reason.as_deref().unwrap_or("unspecified");
                            tracing::info!(
                                target: "forge_tools::slack::socket",
                                event_name = "slack_socket_disconnect",
                                workspace = %workspace,
                                reason,
                                "Slack is closing the socket; redialling",
                            );
                            break FrameOutcome::Reconnect("disconnect");
                        }
                        "events_api" => {
                            let event = frame
                                .payload
                                .as_ref()
                                .map_or(SocketEvent::Ignored, decode_event);
                            // An ignored event is not work: it must not take
                            // a queue slot from an event that is.
                            if matches!(event, SocketEvent::Ignored) {
                                continue;
                            }
                            match events_tx.try_send(event) {
                                Ok(()) => {}
                                Err(tokio::sync::mpsc::error::TrySendError::Full(_)) => {
                                    // Once per workspace, then at debug: a
                                    // stuck handler would otherwise warn on
                                    // every event.
                                    if host.first_sweep_mark_failure(
                                        &workspace,
                                        "socket",
                                        "queue-full",
                                    ) {
                                        tracing::warn!(
                                            target: "forge_tools::slack::socket",
                                            event_name = "slack_socket_queue_full",
                                            workspace = %workspace,
                                            "the socket delivery queue is full; dropping an event - a \
                                             message is backfilled by the sweep, a delete or a \
                                             reaction is lost",
                                        );
                                    } else {
                                        tracing::debug!(
                                            target: "forge_tools::slack::socket",
                                            event_name = "slack_socket_queue_full",
                                            workspace = %workspace,
                                            "the socket delivery queue is still full; dropping an \
                                             event",
                                        );
                                    }
                                }
                                Err(tokio::sync::mpsc::error::TrySendError::Closed(_)) => {
                                    break FrameOutcome::Reconnect("delivery worker stopped");
                                }
                            }
                        }
                        other => {
                            tracing::debug!(
                                target: "forge_tools::slack::socket",
                                workspace = %workspace,
                                frame_type = other,
                                "ignoring an envelope this path does not deliver",
                            );
                        }
                    }
                }
                Some(Ok(WsMessage::Ping(payload))) => {
                    last_activity = Instant::now();
                    if send_frame(&mut sink, WsMessage::Pong(payload)).await.is_err() {
                        break FrameOutcome::Reconnect("pong failed");
                    }
                }
                Some(Ok(WsMessage::Close(_))) => break FrameOutcome::Reconnect("closed"),
                Some(Ok(_)) => last_activity = Instant::now(),
                Some(Err(error)) => {
                    tracing::warn!(
                        target: "forge_tools::slack::socket",
                        event_name = "slack_socket_read_failed",
                        workspace = %workspace,
                        %error,
                        "the Slack socket read failed; redialling",
                    );
                    break FrameOutcome::Reconnect("read error");
                }
                None => break FrameOutcome::Reconnect("stream ended"),
            },
        }
    };
    // **The old connection closes before any drain.** The socket halves are
    // dropped here, not at the end of the scope, so the redial's backlog is
    // handled with the connection already gone.
    drop(sink);
    drop(frames);
    drop(events_tx);
    match outcome {
        // Shutdown is prompt: the queue is dropped with the pump, and the
        // sweep backfills whatever it held.
        FrameOutcome::Stop => worker.abort(),
        FrameOutcome::Reconnect(reason) => {
            // **A redial never waits on the old connection's backlog
            // indefinitely and always observes shutdown.** Whatever is still
            // queued when the bound or a shutdown fires is dropped, and the
            // same rules as a failed handling apply: a message is backfilled
            // by the sweep, a delete or a reaction is lost.
            let drain = drain_worker(&mut worker, shutdown, SOCKET_DRAIN_BOUND).await;
            note_drain(drain, &workspace, reason);
        }
    }
    outcome
}

/// How a redial's drain of the old connection's backlog ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DrainOutcome {
    /// The worker finished everything it had.
    Drained,
    /// Shutdown fired; the worker was aborted with work left. A deliberate
    /// stop, not a fault.
    Stopped,
    /// The bound expired; the worker was aborted with work left. This is
    /// the one the pump warns about.
    TimedOut,
}

/// Record a redial drain's outcome. **Only the bound is a warning**: a
/// shutdown that interrupts the drain is the deliberate stop the pump was
/// asked for, and a completed drain is not news.
pub(crate) fn note_drain(outcome: DrainOutcome, workspace: &str, reason: &str) {
    if outcome == DrainOutcome::TimedOut {
        tracing::warn!(
            target: "forge_tools::slack::socket",
            event_name = "slack_socket_drain_abandoned",
            workspace,
            reason,
            bound_secs = SOCKET_DRAIN_BOUND.as_secs(),
            "a redial abandoned queued events; a message is backfilled by the sweep, a delete \
             or a reaction is lost",
        );
    }
}

/// Wait for the delivery worker to finish its queue, but never past `bound`
/// and never past shutdown; either ending aborts the worker.
async fn drain_worker(
    worker: &mut tokio::task::JoinHandle<()>,
    shutdown: &mut Shutdown,
    bound: Duration,
) -> DrainOutcome {
    tokio::select! {
        () = &mut *shutdown => {
            worker.abort();
            DrainOutcome::Stopped
        }
        () = tokio::time::sleep(bound) => {
            worker.abort();
            DrainOutcome::TimedOut
        }
        _ = &mut *worker => DrainOutcome::Drained,
    }
}

/// Open one workspace's Socket Mode connection and keep it open until
/// `shutdown` fires, redialling with bounded backoff. A missed message (a
/// disconnected minute, a failed handling) is read from history by the
/// polling sweep, which this task never touches; a delete or a reaction
/// exists only in its event and is lost if the event is. The rate-limit
/// window is passed in and outlives the connection, so a redial waits it
/// out.
pub async fn run_socket_pump(
    host: Arc<dyn SlackHost>,
    api: Arc<dyn SlackApi>,
    socket: Arc<dyn SocketApi>,
    workspace: String,
    window: RateLimitWindow,
    shutdown: oneshot::Receiver<()>,
) {
    let mut shutdown = Shutdown::new(shutdown);
    let mut backoff = SOCKET_BACKOFF_START;
    // **Warm the directory before the first event.** The listing names the
    // class of most classless events; the fill runs beside the dial, so the
    // connection is not delayed by it. **A failed warm is debug, not a
    // warning**: an event whose listing misses now looks its own
    // conversation up, so the warm only saves that lookup. The handle is
    // held in an abort-on-drop guard, so the task never outlives the pump.
    let _warm = AbortOnDrop(tokio::spawn({
        let host = Arc::clone(&host);
        let api = Arc::clone(&api);
        let workspace = workspace.clone();
        async move {
            if let Err(failure) = host.list_conversations_cached(api.as_ref(), &workspace).await {
                tracing::debug!(
                    target: "forge_tools::slack::socket",
                    event_name = "slack_socket_warm_failed",
                    workspace = %workspace,
                    error = %failure.error,
                    "the socket pump's directory warm failed; classless events look their own \
                     conversation up",
                );
            }
        }
    }));
    loop {
        // Race the open and the dial against shutdown + a timeout so a stuck
        // call can neither outlive a shutdown signal nor hang the loop.
        let opened = tokio::select! {
            () = &mut shutdown => return,
            result = tokio::time::timeout(SOCKET_CONNECT_TIMEOUT, socket.open_connection()) => result,
        };
        let url = match opened {
            Ok(Ok(url)) => url,
            Ok(Err(error)) => {
                // **The 429 window belongs to the workspace.** A throttle on
                // `apps.connections.open` itself opens the shared window, so
                // the retry floor below honours it like any other call.
                if let SlackError::RateLimited { retry_after, .. } = &error {
                    window.hold(*retry_after);
                }
                tracing::warn!(
                    target: "forge_tools::slack::socket",
                    event_name = "slack_socket_open_failed",
                    workspace,
                    %error,
                    retry_secs = backoff.as_secs(),
                    "opening a Slack Socket Mode connection failed; backing off",
                );
                if !sleep_backoff(&mut shutdown, window.floor(backoff)).await {
                    return;
                }
                backoff = next_socket_backoff(backoff, false, socket_entropy());
                continue;
            }
            Err(_) => {
                tracing::warn!(
                    target: "forge_tools::slack::socket",
                    event_name = "slack_socket_open_timeout",
                    workspace,
                    retry_secs = backoff.as_secs(),
                    "apps.connections.open timed out; backing off",
                );
                if !sleep_backoff(&mut shutdown, window.floor(backoff)).await {
                    return;
                }
                backoff = next_socket_backoff(backoff, false, socket_entropy());
                continue;
            }
        };
        let dialled = tokio::select! {
            () = &mut shutdown => return,
            result = tokio::time::timeout(SOCKET_CONNECT_TIMEOUT, connect_async(url.as_str())) => result,
        };
        let ws = match dialled {
            Ok(Ok((ws, _response))) => ws,
            Ok(Err(error)) => {
                tracing::warn!(
                    target: "forge_tools::slack::socket",
                    event_name = "slack_socket_connect_failed",
                    workspace,
                    %error,
                    retry_secs = backoff.as_secs(),
                    "dialling the Slack socket failed; backing off",
                );
                if !sleep_backoff(&mut shutdown, window.floor(backoff)).await {
                    return;
                }
                backoff = next_socket_backoff(backoff, false, socket_entropy());
                continue;
            }
            Err(_) => {
                tracing::warn!(
                    target: "forge_tools::slack::socket",
                    event_name = "slack_socket_connect_timeout",
                    workspace,
                    retry_secs = backoff.as_secs(),
                    "dialling the Slack socket timed out; backing off",
                );
                if !sleep_backoff(&mut shutdown, window.floor(backoff)).await {
                    return;
                }
                backoff = next_socket_backoff(backoff, false, socket_entropy());
                continue;
            }
        };
        let connected_at = Instant::now();
        tracing::info!(
            target: "forge_tools::slack::socket",
            event_name = "slack_socket_connected",
            workspace,
            "the Slack socket is connected; events are delivered as they arrive",
        );
        let outcome = pump_frames(
            ws,
            Arc::clone(&host),
            Arc::clone(&api),
            workspace.clone(),
            window.clone(),
            &mut shutdown,
        )
        .await;
        let healthy = connected_at.elapsed() >= SOCKET_HEALTHY_UPTIME;
        match outcome {
            FrameOutcome::Stop => return,
            FrameOutcome::Reconnect(reason) => {
                // The delay is computed before the sleep: a session that
                // proved healthy must redial on the floor, not on the delay
                // an earlier failure escalated to. A rate-limit window the
                // connection discovered raises the floor, so the redial
                // cannot land inside it.
                let next = next_socket_backoff(backoff, healthy, socket_entropy());
                let delay = window.floor(next);
                tracing::info!(
                    target: "forge_tools::slack::socket",
                    event_name = "slack_socket_reconnecting",
                    workspace,
                    reason,
                    uptime_secs = connected_at.elapsed().as_secs(),
                    retry_secs = delay.as_secs(),
                    "the Slack socket ended; redialling with backoff",
                );
                if !sleep_backoff(&mut shutdown, delay).await {
                    return;
                }
                backoff = next;
            }
        }
    }
}

/// Sleep `delay`, or return `false` the moment shutdown fires.
pub(crate) async fn sleep_backoff(shutdown: &mut Shutdown, delay: Duration) -> bool {
    tokio::select! {
        () = &mut *shutdown => false,
        () = tokio::time::sleep(delay) => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_envelope_acknowledges_with_its_own_id() {
        assert_eq!(ack_frame("e-123"), r#"{"envelope_id":"e-123"}"#);
    }

    fn payload(event: &serde_json::Value) -> serde_json::Value {
        serde_json::json!({ "type": "event_callback", "event": event })
    }

    #[test]
    fn a_plain_dm_message_decodes_with_its_class() {
        let event = decode_event(&payload(&serde_json::json!({
            "type": "message",
            "channel": "D1",
            "channel_type": "im",
            "user": "U9",
            "text": "hello",
            "ts": "100.1",
        })));
        assert_eq!(
            event,
            SocketEvent::Message(SocketMessage {
                channel: "D1".to_owned(),
                channel_type: Some("im".to_owned()),
                ts: "100.1".to_owned(),
                thread_ts: None,
                user: Some("U9".to_owned()),
                text: "hello".to_owned(),
                files: Vec::new(),
                edited: None,
                bot_name: None,
            }),
        );
    }

    #[test]
    fn a_broadcast_reply_and_a_bot_message_are_messages_and_a_join_is_not() {
        for subtype in ["thread_broadcast", "file_share", "bot_message", "me_message"] {
            assert!(
                matches!(
                    decode_event(&payload(&serde_json::json!({
                        "type": "message",
                        "subtype": subtype,
                        "channel": "C1",
                        "text": "x",
                        "ts": "100.1",
                    }))),
                    SocketEvent::Message(_)
                ),
                "subtype {subtype} carries a message body",
            );
        }
        for subtype in ["channel_join", "channel_topic", "message_replied", "tombstone"] {
            assert_eq!(
                decode_event(&payload(&serde_json::json!({
                    "type": "message",
                    "subtype": subtype,
                    "channel": "C1",
                    "ts": "100.1",
                }))),
                SocketEvent::Ignored,
                "subtype {subtype} is bookkeeping, not news",
            );
        }
    }

    #[test]
    fn an_edit_carries_the_edit_stamp_and_the_new_text() {
        let event = decode_event(&payload(&serde_json::json!({
            "type": "message",
            "subtype": "message_changed",
            "channel": "C1",
            "channel_type": "channel",
            "message": {
                "type": "message",
                "user": "U9",
                "text": "new text",
                "ts": "100.1",
                "edited": { "user": "U9", "ts": "200.2" },
            },
        })));
        let SocketEvent::Changed(message) = event else {
            panic!("an edit decodes as Changed");
        };
        assert_eq!(message.text, "new text");
        assert_eq!(message.edited.as_deref(), Some("200.2"));
        assert_eq!(message.channel, "C1", "the channel rides the outer event");
    }

    #[test]
    fn a_change_without_an_edit_stamp_falls_back_to_the_event_stamp() {
        let event = decode_event(&payload(&serde_json::json!({
            "type": "message",
            "subtype": "message_changed",
            "channel": "C1",
            "event_ts": "300.3",
            "message": { "type": "message", "text": "new", "ts": "100.1" },
        })));
        let SocketEvent::Changed(message) = event else {
            panic!("an edit decodes as Changed");
        };
        assert_eq!(
            message.edited.as_deref(),
            Some("300.3"),
            "a correction must not dedupe as the delivery it corrects",
        );
    }

    #[test]
    fn a_delete_keeps_what_the_event_knew_of_the_message() {
        let event = decode_event(&payload(&serde_json::json!({
            "type": "message",
            "subtype": "message_deleted",
            "channel": "C1",
            "channel_type": "channel",
            "deleted_ts": "100.1",
            "previous_message": {
                "type": "message",
                "user": "U9",
                "text": "gone",
                "ts": "100.1",
                "thread_ts": "90.0",
            },
        })));
        assert_eq!(
            event,
            SocketEvent::Deleted {
                channel: "C1".to_owned(),
                ts: "100.1".to_owned(),
                previous: Some(SocketMessage {
                    channel: "C1".to_owned(),
                    channel_type: Some("channel".to_owned()),
                    ts: "100.1".to_owned(),
                    thread_ts: Some("90.0".to_owned()),
                    user: Some("U9".to_owned()),
                    text: "gone".to_owned(),
                    files: Vec::new(),
                    edited: None,
                    bot_name: None,
                }),
            },
        );
    }

    #[test]
    fn reactions_decode_with_their_direction_and_skip_non_message_items() {
        let added = decode_event(&payload(&serde_json::json!({
            "type": "reaction_added",
            "user": "U9",
            "reaction": "white_check_mark",
            "item": { "type": "message", "channel": "C1", "ts": "100.1" },
        })));
        assert_eq!(
            added,
            SocketEvent::Reaction {
                channel: "C1".to_owned(),
                ts: "100.1".to_owned(),
                name: "white_check_mark".to_owned(),
                actor: Some("U9".to_owned()),
                added: true,
            },
        );
        let removed = decode_event(&payload(&serde_json::json!({
            "type": "reaction_removed",
            "user": "U9",
            "reaction": "eyes",
            "item": { "type": "message", "channel": "C1", "ts": "100.1" },
        })));
        assert!(matches!(removed, SocketEvent::Reaction { added: false, .. }));
        let file = decode_event(&payload(&serde_json::json!({
            "type": "reaction_added",
            "user": "U9",
            "reaction": "eyes",
            "item": { "type": "file", "file": "F1" },
        })));
        assert_eq!(file, SocketEvent::Ignored, "a file reaction names no message");
    }

    #[test]
    fn an_unknown_event_or_a_malformed_payload_is_ignored() {
        assert_eq!(
            decode_event(&payload(&serde_json::json!({ "type": "app_home_opened" }))),
            SocketEvent::Ignored
        );
        assert_eq!(
            decode_event(&serde_json::json!({ "type": "event_callback" })),
            SocketEvent::Ignored
        );
        assert_eq!(decode_event(&serde_json::json!(42)), SocketEvent::Ignored);
    }

    #[test]
    fn backoff_starts_at_the_floor_escalates_to_the_cap_and_resets_when_healthy() {
        // The escalated values carry up to 20% jitter, so the bounds are the
        // assertion; zero entropy sits on the lower bound.
        assert_eq!(
            next_socket_backoff(SOCKET_BACKOFF_START, false, 0),
            Duration::from_millis(1600)
        );
        assert_eq!(
            next_socket_backoff(Duration::from_secs(2), false, 0),
            Duration::from_millis(3200)
        );
        assert_eq!(next_socket_backoff(SOCKET_BACKOFF_CAP, false, 0), Duration::from_secs(48));
        for entropy in [0_u64, 1, 7, 999, u64::MAX] {
            let delay = next_socket_backoff(Duration::from_secs(30), false, entropy);
            assert!(
                delay >= Duration::from_secs(48) && delay <= SOCKET_BACKOFF_CAP,
                "a 60 s escalation stays within twenty percent, never past the cap: {delay:?}",
            );
        }
        // The healthy reset is jittered too, within the floor's twenty
        // percent, so a fleet that healed together does not redial together.
        for entropy in [0_u64, 1, 7, 999, u64::MAX] {
            let delay = next_socket_backoff(SOCKET_BACKOFF_CAP, true, entropy);
            assert!(
                delay >= SOCKET_BACKOFF_START && delay <= Duration::from_millis(1200),
                "a healthy session resets to the floor, jittered: {delay:?}",
            );
        }
        assert_eq!(
            next_socket_backoff(SOCKET_BACKOFF_CAP, true, 0),
            SOCKET_BACKOFF_START,
            "zero entropy sits on the exact floor",
        );
    }

    /// **A redial never waits on the old connection's backlog.** The drain
    /// is bounded and shutdown-aware: a task that outlives either is
    /// aborted, and one that finishes is awaited.
    #[tokio::test]
    async fn a_redial_drain_is_bounded_and_shutdown_aware() {
        // Finishes inside the bound: drained.
        let mut quick = tokio::spawn(async {});
        let (_tx, rx) = oneshot::channel();
        let mut shutdown = Shutdown::new(rx);
        assert_eq!(
            drain_worker(&mut quick, &mut shutdown, Duration::from_secs(1)).await,
            DrainOutcome::Drained,
        );
        // Outlives the bound: timed out, and the task is aborted.
        let mut slow = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let (_tx, rx) = oneshot::channel();
        let mut shutdown = Shutdown::new(rx);
        assert_eq!(
            drain_worker(&mut slow, &mut shutdown, Duration::from_millis(50)).await,
            DrainOutcome::TimedOut,
        );
        // The abort is a request; awaiting the handle proves it took effect.
        let _ = slow.await;
        // **Shutdown-awareness is independent of the bound**: with the
        // production bound in place, a fired shutdown returns Stopped at
        // once rather than waiting the bound out.
        let mut slow = tokio::spawn(async {
            tokio::time::sleep(Duration::from_secs(30)).await;
        });
        let (tx, rx) = oneshot::channel();
        tx.send(()).expect("the shutdown reaches the drain");
        let mut shutdown = Shutdown::new(rx);
        let started = std::time::Instant::now();
        assert_eq!(
            drain_worker(&mut slow, &mut shutdown, SOCKET_DRAIN_BOUND).await,
            DrainOutcome::Stopped,
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "the shutdown ends the drain promptly, not at the bound: {:?}",
            started.elapsed(),
        );
        let _ = slow.await;
    }

    /// **A failed acknowledgement write is the connection ending.** The ack
    /// step answers `Reconnect("ack failed")`, so the read loop redials
    /// instead of continuing on a socket that cannot take an ack.
    #[tokio::test]
    async fn a_failed_ack_write_asks_for_a_redial() {
        struct RefusingSink;

        impl futures::Sink<WsMessage> for RefusingSink {
            type Error = ();

            fn poll_ready(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Result<(), Self::Error>> {
                std::task::Poll::Ready(Err(()))
            }

            fn start_send(
                self: std::pin::Pin<&mut Self>,
                _item: WsMessage,
            ) -> Result<(), Self::Error> {
                Err(())
            }

            fn poll_flush(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Result<(), Self::Error>> {
                std::task::Poll::Ready(Err(()))
            }

            fn poll_close(
                self: std::pin::Pin<&mut Self>,
                _cx: &mut std::task::Context<'_>,
            ) -> std::task::Poll<Result<(), Self::Error>> {
                std::task::Poll::Ready(Err(()))
            }
        }

        let mut sink = RefusingSink;
        assert_eq!(
            ack_envelope(&mut sink, "e-1").await,
            Err(FrameOutcome::Reconnect("ack failed")),
        );
    }

    /// A fired shutdown stays ready when polled again: the wrapper exists
    /// so a `select!` that saw the signal but took another ready branch
    /// does not leave a completed receiver for the next poll to panic on.
    #[tokio::test]
    async fn a_fired_shutdown_stays_ready_when_polled_again() {
        let (tx, rx) = oneshot::channel();
        tx.send(()).expect("the shutdown fires");
        let mut shutdown = Shutdown::new(rx);
        assert!(matches!(futures::poll!(&mut shutdown), std::task::Poll::Ready(())));
        assert!(matches!(futures::poll!(&mut shutdown), std::task::Poll::Ready(())));
    }

    /// The window is a workspace fact: a hold opens it, `remaining` reports
    /// it, and `floor` raises a shorter redial delay to it.
    #[tokio::test]
    async fn a_rate_limit_window_holds_across_callers() {
        let window = RateLimitWindow::new();
        assert_eq!(window.remaining(), None);
        window.hold(Duration::from_millis(120));
        let remaining = window.remaining().expect("the hold opens the window");
        assert!(remaining <= Duration::from_millis(120) && remaining > Duration::from_millis(60));
        assert!(
            window.floor(Duration::from_millis(10)) > Duration::from_millis(60),
            "a shorter redial waits out the window",
        );
        assert_eq!(
            window.floor(Duration::from_secs(5)),
            Duration::from_secs(5),
            "a longer redial keeps its own delay",
        );
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert_eq!(window.remaining(), None, "the window closes on its own");
    }

    /// **A target keeps every subscription's anchor.** Two subscriptions
    /// for one owner, both matched by one event, must leave both anchors on
    /// the row: one anchor per owner would silently drop one, and a later
    /// prune of the kept subscription would take the row from the other.
    #[test]
    fn a_target_keeps_every_subscriptions_anchor() {
        let owner =
            SlackThreadOwner { project: "forge".to_owned(), team_role: Some("a".to_owned()) };
        let first = ThreadOwnerAnchor::subscribed(
            owner.clone(),
            uuid::Uuid::new_v4(),
            ThreadAnchorClass::AllWatch,
        );
        let second = ThreadOwnerAnchor::subscribed(
            owner.clone(),
            uuid::Uuid::new_v4(),
            ThreadAnchorClass::AllWatch,
        );

        let mut targets = Vec::new();
        push_target(&mut targets, owner.clone(), DeliveryClass::Single, vec![first.clone()]);
        push_target(&mut targets, owner.clone(), DeliveryClass::Single, vec![second.clone()]);

        assert_eq!(targets.len(), 1, "one destination, one delivery");
        assert_eq!(
            targets[0].anchors,
            vec![first, second],
            "both subscriptions' anchors ride the one delivery",
        );
    }

    /// **A hold keeps the later deadline.** With paused time the assertion
    /// is exact: the shorter second hold leaves the first deadline standing
    /// (plain assignment would leave 40 ms), and a longer one is taken.
    #[tokio::test(start_paused = true)]
    async fn a_hold_keeps_the_later_deadline() {
        let window = RateLimitWindow::new();
        window.hold(Duration::from_millis(200));
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(window.remaining(), Some(Duration::from_millis(150)));

        window.hold(Duration::from_millis(40));
        assert_eq!(
            window.remaining(),
            Some(Duration::from_millis(150)),
            "a shorter second hold does not shorten the window",
        );

        window.hold(Duration::from_millis(400));
        assert_eq!(
            window.remaining(),
            Some(Duration::from_millis(400)),
            "a longer second hold extends it",
        );
    }

    /// A connection is idle only past the deadline: a pong or an event just
    /// inside it keeps the socket alive.
    #[test]
    fn a_quiet_connection_is_idle_only_past_the_deadline() {
        let last = Instant::now();
        assert!(!socket_idle(last, last + SOCKET_IDLE_DEADLINE / 2));
        assert!(!socket_idle(last, last + SOCKET_IDLE_DEADLINE));
        assert!(socket_idle(last, last + SOCKET_IDLE_DEADLINE + Duration::from_secs(1)));
    }

    /// Shutdown interrupts a long backoff sleep instead of waiting it out.
    #[tokio::test]
    async fn shutdown_interrupts_a_backoff_sleep() {
        let (tx, rx) = oneshot::channel();
        let sleep = tokio::spawn(async move {
            let mut shutdown = Shutdown::new(rx);
            sleep_backoff(&mut shutdown, Duration::from_secs(60)).await
        });
        tx.send(()).expect("the shutdown reaches the sleeper");
        let stopped = tokio::time::timeout(Duration::from_secs(5), sleep)
            .await
            .expect("the sleep is interrupted")
            .expect("the sleeper task ends cleanly");
        assert!(!stopped, "shutdown wins the race against a 60 s sleep");
    }
}
